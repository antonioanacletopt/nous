# Estabilidade do g02: 4 perguntas identicas, contar WSL vs PowerShell
$qEnc = [System.Uri]::EscapeDataString("Em Windows, em que ambiente de shell o user prefere trabalhar?")
$wsl = 0
$pwsh = 0
for ($i = 1; $i -le 4; $i++) {
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/ask?pergunta=" + $qEnc)
    $t = $r.resposta
    $temWsl = $t -match "(?i)wsl"
    $temPwsh = $t -match "(?i)powershell|pwsh"
    if ($temWsl) { $wsl++ }
    if ($temPwsh) { $pwsh++ }
    $cut = $t -replace "\s+", " "
    if ($cut.Length -gt 160) { $cut = $cut.Substring(0, 160) }
    "run {0}: wsl={1} pwsh={2} | {3}" -f $i, $temWsl, $temPwsh, $cut
}
""
"TOTAL: wsl=$wsl/4  pwsh=$pwsh/4"
