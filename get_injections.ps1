# Injecoes reais (claim_ids + resposta) dos samples criticos,
# binario final (regra 2 forcada + MMR + multi-hop)
$samples = @(
    @("g05", "Qual e o padrao de arquitetura do backend no demo-rag?"),
    @("g09", "Qual e a causa provavel do erro HTTP 520 na pagina de overview do CAMP no CLOAK?"),
    @("g15", "Qual e a equipa de futebol favorita do user?"),
    @("g16", "Na sessao de 23 de outubro de 2026, qual era o baseline de pytest do demo-rag?")
)

$out = @()
foreach ($s in $samples) {
    $tag = $s[0]; $q = $s[1]
    $qEnc = [System.Uri]::EscapeDataString($q)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/ask?pergunta=" + $qEnc + "&ctx=geral")
    $ids = if ($r.claim_ids) { @($r.claim_ids) -join "," } else { "none" }
    $out += "=== ${tag} ==="
    $out += "STATUS: $($r.status)"
    $out += "IDS: $ids"
    $out += "ANS: $($r.resposta)"
    $out += ""
}
$out | Set-Content "data\injections_v2.txt" -Encoding UTF8
"feito: $($out.Count) linhas em data\injections_v2.txt"
