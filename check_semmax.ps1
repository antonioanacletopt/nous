# semmax (cobertura semantica sobre TODAS as claims) dos 16 goldens
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
foreach ($s in $g) {
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/semmax?pergunta=" + $qEnc)
    $top = @($r.top)
    "{0}: max={1} (id {2}) | 2o={3} 3o={4}" -f $s.id, $top[0].sim, $top[0].id, $top[1].sim, $top[2].sim
}
