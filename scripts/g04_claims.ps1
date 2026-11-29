# diagnostico g04: as claims do prompt (primary)
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000" -TimeoutSec 60
$ids = @("c2970","c4745","c2855","c6386","c5151","c1928","c5235","c2810","c5825","c4608","c2541","c7798","c5964","c357","c2650","c17040")
$out = @()
foreach ($id in $ids) {
    $pref = "[" + $id + "] "
    $hit = $null
    foreach ($c in $v.claims) {
        if ($c.StartsWith($pref)) { $hit = $c; break }
    }
    if ($hit) {
        if ($hit.Length -gt 260) { $hit = $hit.Substring(0, 260) }
        $out += $hit
    } else {
        $out += ($id + " (ausente)")
    }
    $out += "-----"
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g04_claims.txt"
"gravado: $($out.Count) linhas"
