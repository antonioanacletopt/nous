# Cobertura do g15 no matching EXATO do Rust (probes_match = substring
# no claim_hay; aqui aproximamos com o texto bruto + metadata das claims)
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000"
$lines = @($v.claims)
"total claims: $($lines.Count)"
foreach ($t in @("futebol","favorita","equipa","user")) {
    $hits = @($lines | Where-Object { $_ -match [regex]::Escape($t) })
    "substring '{0}': {1} hits" -f $t, $hits.Count
    foreach ($h in $hits | Select-Object -First 3) {
        $tid = ($h -split '^\[')[1]
        $cut = $h
        if ($cut.Length -gt 200) { $cut = $cut.Substring(0,200) }
        "    [$tid] $cut"
    }
}
