# diagnostico: as claims que entraram no prompt da pergunta
# "Como me chamo e em que projeto estamos?" (as que ancoram o estilo)
$ids = 'c4886','c6295','c3397','c5291','c965','c1953','c5284','c1777','c6695','c47'
foreach ($id in $ids) {
    $c = (Invoke-RestMethod ("http://127.0.0.1:8642/v1/claims?id=" + $id) -TimeoutSec 20).claim
    if ($c) { $c.Substring(0, [Math]::Min(200, $c.Length)) } else { "${id}: (nao encontrada)" }
}
