# diagnostico g13 (2): texto COMPLETO das claims decisivas
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000" -TimeoutSec 60
$ids = @("c16286","c2810","c2342","c8275","c1623","c948","c521","c1360")
$out = @()
foreach ($id in $ids) {
    $pref = "[" + $id + "] "
    $hit = $null
    foreach ($c in $v.claims) {
        if ($c.StartsWith($pref)) { $hit = $c; break }
    }
    if ($hit) { $out += $hit } else { $out += ($id + " (ausente)") }
    $out += "====="
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g13_full.txt"
"gravado: $($out.Count) linhas"
