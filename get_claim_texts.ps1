# Ler os textos de claims especificas via rota /v1/claims do daemon
$ids = @("c7280","c12460","c4886","c6295","c9423","c3397","c8845","c12062","c9928","c16134","c12307","c6759")
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims"
$lines = @($v.claims)
"total no grafo (limitado pela rota): $($lines.Count)"
foreach ($id in $ids) {
    $m = @($lines | Where-Object { $_ -match "^\[$id\] \[" })
    if ($m.Count -gt 0) {
        "=== $id ==="
        $t = $m[0]
        if ($t.Length -gt 800) { $t = $t.Substring(0, 800) }
        $t
        ""
    } else {
        "=== $id === NAO EXISTE / fora do limite da rota"
        ""
    }
}
