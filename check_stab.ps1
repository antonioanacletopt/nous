# Teste de estabilidade: N corridas da mesma amostra golden via
# /v1/debug/ask (o caminho real do oraculo). Para cada corrida:
# quantas esperadas aparecem, overall, e o inicio da resposta.
# Uso: pwsh -File check_stab.ps1 -id g04 [-n 4]
param(
    [Parameter(Mandatory = $true)][string]$id,
    [int]$n = 4
)
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
$s = $g | Where-Object { $_.id -eq $id }
$qEnc = [System.Uri]::EscapeDataString($s.pergunta)

function NormPt([string]$v) {
    $v = $v.ToLower()
    $v = $v -replace "[áàãâ]", "a" -replace "[éê]", "e" -replace "í", "i" -replace "[óõô]", "o" -replace "ú", "u" -replace "ç", "c"
    return $v
}

"===== $($s.id) :: $($s.pergunta)"
"esperadas: [$($s.esperadas -join ',')]"
$tot = @{}
foreach ($e in $s.esperadas) { $tot[(NormPt $e)] = 0 }
for ($i = 1; $i -le $n; $i++) {
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/ask?pergunta=" + $qEnc)
    $a = NormPt $r.resposta
    $hits = @()
    foreach ($e in $s.esperadas) {
        $k = NormPt $e
        if ($a -like "*$k*") { $hits += $e; $tot[$k]++ }
    }
    $kw = if ($s.esperadas.Count -gt 0) { $hits.Count / $s.esperadas.Count } else { 1.0 }
    $cut = ($r.resposta -replace "\s+", " ")
    if ($cut.Length -gt 170) { $cut = $cut.Substring(0, 170) }
    "run {0}: status={1} kw={2}/{3} overall={4:N2} | {5}" -f $i, $r.status, $hits.Count, $s.esperadas.Count, (0.5 * $kw + 0.3 + 0.2), $cut
}
""
"TOTAL por esperada:"
foreach ($e in $s.esperadas) { "  {0}: {1}/{2}" -f $e, $tot[(NormPt $e)], $n }
