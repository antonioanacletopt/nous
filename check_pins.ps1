# Verificar os pins do golden: o pin tem de estar no primary (com
# top_k=20 e 6 gates, o pin tem de estar nos primeiros 14 do primary)
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
$pins = @($g | Where-Object { $_.claim })
foreach ($s in $pins) {
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc)
    $primary = @($r.primary)
    $pos = -1
    for ($i = 0; $i -lt $primary.Count; $i++) {
        if ($primary[$i] -eq $s.claim) { $pos = $i; break }
    }
    $isGate = @($r.gates) -contains $s.claim
    $ok = "OK"
    if ($pos -lt 0 -and -not $isGate) { $ok = "FALHA (fora do prompt)" }
    elseif ($pos -ge 14 -and -not $isGate) { $ok = "FALHA (pos {0} >= 14)" -f $pos }
    if ($isGate) { $pos = "gate" }
    "{0}: pin={1} pos_no_primary={2} -> {3}" -f $s.id, $s.claim, $pos, $ok
}
