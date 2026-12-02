/// Buffer RAW: log de append (v6). Durante o dia so se escreve; o sono e
/// que filtra, classifica e reorganiza. O cursor de leitura fica no grafo
/// (Meta {key: "raw_cursor"}), por isso o log nunca precisa de ser tocado.
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RawEntry {
    pub ts: i64,
    pub source: String,
    pub text: String,
    /// v8 (passo 2): de onde veio a conversa (ex.: "projeto 'AI - Studies'
    /// (directoria C:\\...)") - entradas antigas nao tem (None)
    #[serde(default)]
    pub context: Option<String>,
    /// pista B (memoria de sessao): o lado da RESPOSTA do intercambio
    /// (o RAW e o log de conversas do daemon; entradas antigas e
    /// capturas sem resposta tem None)
    #[serde(default)]
    pub answer: Option<String>,
    /// pista B (memoria de sessao): o status do ask (ok,
    /// abstained_coverage, ...) — None nas entradas antigas
    #[serde(default)]
    pub status: Option<String>,
}

/// pista B (idempotencia): a mesma mensagem (mesma source, mesmo
/// contexto, mesmo texto) dentro da janela = reenvio (retry do
/// cliente; medido no OpenCode: a mensagem entra uma vez e o harness
/// a reinjeta nas reanunciacoes — se o daemon vir o mesmo ask duas
/// vezes, so deve contar uma conversa). Fora da janela, repetir a
/// mesma pergunta e conversa nova (o user repete de proposito).
pub const DEDUP_WINDOW_SECS: i64 = 600;

pub struct RawLog {
    path: std::path::PathBuf,
}

impl RawLog {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    pub fn append(&self, source: &str, context: Option<&str>, text: &str) -> Result<u64> {
        self.append_answer(source, context, text, None, None)
    }

    /// pista B (memoria de sessao): append do intercambio COM a
    /// resposta — o RAW e o log de conversas do daemon (partilhado
    /// por todas as rotas) e o bloco de sessao do prompt le estes
    /// pares. A idempotencia continua no (source, context, text): o
    /// reenvio nao atualiza a resposta da entrada original.
    pub fn append_answer(
        &self,
        source: &str,
        context: Option<&str>,
        text: &str,
        answer: Option<&str>,
        status: Option<&str>,
    ) -> Result<u64> {
        self.append_at(source, context, text, answer, status, now_ts())
    }

    /// append com ts explicitado (o `append` publica usa now_ts; os
    /// testes precisam de controlar o tempo)
    fn append_at(
        &self,
        source: &str,
        context: Option<&str>,
        text: &str,
        answer: Option<&str>,
        status: Option<&str>,
        ts: i64,
    ) -> Result<u64> {
        // idempotencia: reenvio dentro da janela = no-op (sem
        // escrita, sem duplicado no sono)
        let reenvio = self.lines()?.iter().any(|e| {
            e.source == source
                && e.context.as_deref() == context
                && e.text == text
                && (0..DEDUP_WINDOW_SECS).contains(&(ts - e.ts))
        });
        if reenvio {
            return Ok(self.total()?);
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let entry = RawEntry {
            ts,
            source: source.to_string(),
            text: text.to_string(),
            context: context.map(|c| c.to_string()),
            answer: answer.map(|a| a.to_string()),
            status: status.map(|s| s.to_string()),
        };
        let line = serde_json::to_string(&entry)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(f, "{line}")?;
        Ok(self.total()?)
    }

    /// Entradas ainda nao processadas pelo sono (apos a linha `after`).
    pub fn pending(&self, after: u64) -> Result<Vec<RawEntry>> {
        Ok(self.lines()?.into_iter().skip(after as usize).collect())
    }

    /// passo 7 (retencao do RAW, Q17): move as primeiras `count`
    /// entradas (as processadas pelo ultimo sono) para
    /// raw-archive.jsonl, deixando o buffer so com o pendente. O
    /// arquivo fica LOCAL (o RAW nunca sai da maquina, P3) e e o
    /// historico completo para revisao. A retencao maxima e a
    /// sanitizacao do arquivo continuam em aberto (pergunta 17).
    pub fn archive_processed(&self, count: usize) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let all = self.lines()?;
        let n = count.min(all.len());
        let (moved, rest) = all.split_at(n);
        let arch = self.path.with_file_name("raw-archive.jsonl");
        if let Some(parent) = arch.parent() {
            std::fs::create_dir_all(parent)?;
        }
        {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&arch)?;
            for e in moved {
                writeln!(f, "{}", serde_json::to_string(e)?)?;
            }
        }
        // gravar o resto via tmp + rename (o menos possivel de
        // esbarrar com um append do CLI a correr)
        let mut out = String::new();
        for e in rest {
            out.push_str(&serde_json::to_string(e)?);
            out.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &out)?;
        if std::fs::rename(&tmp, &self.path).is_err() {
            // Windows: rename falha se o destino existir
            let _ = std::fs::remove_file(&self.path);
            std::fs::rename(&tmp, &self.path)?;
        }
        Ok(())
    }

    pub fn total(&self) -> Result<u64> {
        Ok(self.lines()?.len() as u64)
    }

    /// 5.12 (P2.2): o historico completo da conversa — o arquivo
    /// (as entradas que o sono ja processou) + o buffer atual, em
    /// ordem cronologica. E a fonte do RESTAURO da conversa na TUI
    /// (o user nao perde a conversa se o TUI fechar/cair): a
    /// conversa continua disponivel mesmo depois do sono
    pub fn historico(&self) -> Result<Vec<RawEntry>> {
        let mut all = self.arquivo_ler()?;
        all.extend(self.lines()?);
        Ok(all)
    }

    /// o arquivo (append so; nunca e reescrito) — as entradas mais
    /// antigas, ja processadas pelo sono
    fn arquivo_ler(&self) -> Result<Vec<RawEntry>> {
        let arch = self.path.with_file_name("raw-archive.jsonl");
        if !arch.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&arch)?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let e: RawEntry = serde_json::from_str(line)
                .map_err(|e| anyhow!("raw-archive.jsonl linha {}: {e}", i + 1))?;
            out.push(e);
        }
        Ok(out)
    }

    fn lines(&self) -> Result<Vec<RawEntry>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&self.path)?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let e: RawEntry =
                serde_json::from_str(line).map_err(|e| anyhow!("raw.jsonl linha {}: {e}", i + 1))?;
            out.push(e);
        }
        Ok(out)
    }
}

pub fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Formatar epoch secs como "YYYY-MM-DD HH:MM" (UTC) para contexto.
pub fn fmt_ts(ts: i64) -> String {
    let rem = ts.rem_euclid(86400);
    let (hh, mm) = (rem / 3600, (rem % 3600) / 60);
    let (y, m, d) = ts_civil(ts);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// (Ano, mes, dia) civil UTC de epoch secs — a mesma conversao de
/// dias do fmt_ts (Hinnant), partilhada para nao duplicar o
/// algoritmo. O bonus de data do retrieval 7 compara o event_time
/// da claim contra a data ancorada na pergunta com isto.
pub fn ts_civil(ts: i64) -> (i64, i64, i64) {
    let days = ts.div_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Parser simples de "YYYY-MM-DD" ou "YYYY-MM-DD HH:MM" para epoch secs.
/// Devolve None se o formato nao e reconhecido (o modelo pode escrever
/// datas livres; nesse caso o bebe fica sem o "quando").
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = match s.split_once('T').or_else(|| s.split_once(' ')) {
        Some((d, t)) => (d, t),
        None => (s, "00:00"),
    };
    let mut p = date.split('-');
    let y: i64 = p.next()?.parse().ok()?;
    let m: i64 = p.next()?.parse().ok()?;
    let d: i64 = p.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm): (i64, i64) = match time.split_once(':') {
        Some((h, mi)) => (h.parse().ok()?, mi.parse().ok()?),
        None => (0, 0),
    };
    if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
        return None;
    }
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_raw() -> RawLog {
        let d = std::env::temp_dir().join(format!("raw-dedup-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let _ = std::fs::remove_file(d.join("raw.jsonl"));
        RawLog::open(d.join("raw.jsonl"))
    }

    #[test]
    fn append_e_idempotente_dentro_da_janela() {
        let log = tmp_raw();
        let t = now_ts();
        log.append_at("cli", Some("ctx"), "oi", None, None, t).unwrap();
        assert_eq!(log.total().unwrap(), 1);
        // reenvio (2s depois; mesmo source/ctx/texto) = no-op
        let total = log.append_at("cli", Some("ctx"), "oi", None, None, t + 2).unwrap();
        assert_eq!(total, 1, "reenvio dentro da janela nao pode duplicar");
        assert_eq!(log.total().unwrap(), 1);
        // fonte ou contexto diferentes = conversa distinta
        log.append_at("cli", None, "oi", None, None, t + 3).unwrap();
        log.append_at("opencode", Some("ctx"), "oi", None, None, t + 4).unwrap();
        assert_eq!(log.total().unwrap(), 3);
        // fora da janela = o user repete de proposito: e conversa nova
        log.append_at(
            "cli",
            Some("ctx"),
            "oi",
            None,
            None,
            t + DEDUP_WINDOW_SECS + 5,
        )
        .unwrap();
        assert_eq!(log.total().unwrap(), 4);
        let _ = std::fs::remove_file(log.path);
    }

    #[test]
    fn append_answer_guarda_o_par_e_entran_antigas_parseiam() {
        // pista B (memoria de sessao): o par pergunta+resposta fica no
        // RAW (o log de conversas do daemon) e as entradas antigas
        // (sem os campos) continuam a parsear (serde default)
        let d = std::env::temp_dir().join(format!("raw-sessao-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("raw.jsonl");
        let _ = std::fs::remove_file(&p);
        // entrada antiga (formato sem answer/status)
        std::fs::write(
            &p,
            "{\"ts\":1000,\"source\":\"cli\",\"text\":\"oi\"}\n",
        )
        .unwrap();
        let log = RawLog::open(p.clone());
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].answer, None, "entrada antiga tem answer=None");
        assert_eq!(all[0].status, None);
        // par completo
        log.append_answer("cli", Some("ctx"), "qual e o projeto?", Some("nous"), Some("ok"))
            .unwrap();
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].answer.as_deref(), Some("nous"));
        assert_eq!(all[1].status.as_deref(), Some("ok"));
        // reenvio com resposta = no-op (a entrada original nao muda)
        log.append_answer("cli", Some("ctx"), "qual e o projeto?", Some("OUTRA"), Some("ok"))
            .unwrap();
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].answer.as_deref(), Some("nous"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn p22_historico_e_arquivo_mais_buffer_em_ordem() {
        // 5.12 (P2.2): o historico completo (a fonte do restauro da
        // conversa na TUI) = o arquivo (o que o sono ja processou) +
        // o buffer atual, em ordem cronologica
        let d = std::env::temp_dir().join(format!("raw-p22-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("raw.jsonl");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(d.join("raw-archive.jsonl"));
        let log = RawLog::open(p.clone());
        log.append_answer("cli", Some("c1"), "p1", Some("r1"), None).unwrap();
        log.append_answer("cli", Some("c2"), "p2", Some("r2"), None).unwrap();
        // o sono processa a 1a: vai para o arquivo
        log.archive_processed(1).unwrap();
        // e a conversa continua no buffer
        log.append_answer("cli", Some("c3"), "p3", Some("r3"), None)
            .unwrap();
        // o buffer so tem o pendente
        assert_eq!(log.total().unwrap(), 2);
        // o historico tem os tres, na ordem em que aconteceram
        let h = log.historico().unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].text, "p1");
        assert_eq!(h[1].text, "p2");
        assert_eq!(h[2].text, "p3");
        // sem arquivo = so o buffer (mesma coisa)
        let _ = std::fs::remove_file(d.join("raw-archive.jsonl"));
        let h = log.historico().unwrap();
        assert_eq!(h.len(), 2);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_dir_all(&d);
    }
}
