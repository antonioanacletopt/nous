# diagnostico g13: as claims do prompt (primary + expanded)
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000" -TimeoutSec 60
$ids = @("c16286","c2810","c521","c3393","c7182","c8275","c13","c1623","c2342","c6504","c4201","c1360","c3755","c5546","c15085","c948","c5800")
$out = @()
foreach ($id in $ids) {
    $pref = "[" + $id + "] "
    $hit = $null
    foreach ($c in $v.claims) {
        if ($c.StartsWith($pref)) { $hit = $c; break }
    }
    if ($hit) {
        if ($hit.Length -gt 320) { $hit = $hit.Substring(0, 320) }
        $out += $hit
    } else {
        $out += ($id + " (ausente)")
    }
    $out += "-----"
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g13_claims.txt"
"gravado: $($out.Count) linhas"
