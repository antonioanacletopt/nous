# diagnostico g04 (3): corpo real das claims
function Get-Body($c) {
    $idx = $c.IndexOf("}] ")
    if ($idx -gt 0) { return $c.Substring($idx + 3) }
    return $c
}
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000" -TimeoutSec 60
$out = @()
$out += "== (a) CORPO com 'zero (erros|warnings)' (max 15) =="
$z = 0
foreach ($c in $v.claims) {
    $b = Get-Body $c
    if ($b -match "(?i)zero (erros|warnings|defeitos|bugs)") {
        $z++
        if ($z -le 15) {
            $id = ($c -replace "^\[([^\]]+)\].*$", "$1")
            $t = if ($b.Length -gt 220) { $b.Substring(0, 220) } else { $b }
            $out += ($id + " :: " + $t)
            $out += "-----"
        }
    }
}
$out += "total: $z"
$out += ""
$out += "== (b) CORPO das claims do prompt g04 =="
$ids = @("c2970","c4745","c2855","c6386","c5151","c1928","c5235","c2810","c5825","c4608","c2541","c7798","c5964","c357","c2650","c17040")
foreach ($id in $ids) {
    $pref = "[" + $id + "] "
    $hit = $null
    foreach ($c in $v.claims) {
        if ($c.StartsWith($pref)) { $hit = $c; break }
    }
    if ($hit) {
        $b = Get-Body $hit
        if ($b.Length -gt 240) { $b = $b.Substring(0, 240) }
        $out += ($id + " :: " + $b)
    } else {
        $out += ($id + " (ausente)")
    }
    $out += "-----"
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g04_body2.txt"
"gravado: $($out.Count) linhas"
