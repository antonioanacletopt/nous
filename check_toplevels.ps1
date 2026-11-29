# top_rel de cada pergunta do golden (debug/select, sem LLM)
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
foreach ($s in $g) {
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=5")
    "{0}: top_rel={1}" -f $s.id, $r.top_rel
}
