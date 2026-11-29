# max_sim (cobertura semantica bge-m3) de cada golden
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
foreach ($s in $g) {
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=25")
    $sims = @($r.candidatos | ForEach-Object { $_.sim } | Sort-Object -Descending)
    "{0}: top_rel={1} max_sim={2} s2={3} s3={4}" -f $s.id, $r.top_rel, $sims[0], $sims[1], $sims[2]
}
