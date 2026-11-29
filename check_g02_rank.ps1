$qEnc = [System.Uri]::EscapeDataString("Em Windows, em que ambiente de shell o user prefere trabalhar?")
$r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=100")
"top_rel: $($r.top_rel)  embed: $($r.embed)  n_candidatos: $(@($r.candidatos).Count)"
""
"WSL ids: c16814,c5798,c17029,c5281,c7072,c8788"
"--- posicao de cada WSL no ranking fundido (limit=100):"
foreach ($k in $r.candidatos) {
    if ("c16814","c5798","c17029","c5281","c7072","c8788" -contains $k.id) {
        "  #{0} {1} kind={2} rel={3} sim={4} rec={5} imp={6} dbonus={7} score={8} in_primary={9}" -f $k.rank, $k.id, $k.kind, $k.rel, $k.sim, $k.rec, $k.imp, $k.dbonus, $k.score, $k.in_primary
    }
}
""
"--- TOP 20 fundido (para comparar os componentes):"
foreach ($k in (@($r.candidatos) | Select-Object -First 20)) {
    "  #{0} {1} kind={2} rel={3} sim={4} rec={5} imp={6} dbonus={7} score={8} ip={9}" -f $k.rank, $k.id, $k.kind, $k.rel, $k.sim, $k.rec, $k.imp, $k.dbonus, $k.score, $k.in_primary
}
