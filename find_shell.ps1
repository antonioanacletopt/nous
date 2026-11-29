# Procurar claims sobre shell/WSL/PowerShell no grafo inteiro
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000"
$lines = @($v.claims)
"total: $($lines.Count)"
$hits = @($lines | Where-Object { $_ -match '(?i)wsl|windows subsystem|prefer.*shell|shell.*prefer|ambiente de shell|powershell' })
"hits: $($hits.Count)"
foreach ($h in $hits | Select-Object -First 15) {
    $t = $h
    if ($t.Length -gt 400) { $t = $t.Substring(0, 400) }
    "---"
    $t
    ""
}
