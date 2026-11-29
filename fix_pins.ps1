# Para cada amostra com pin quebrado: procurar no top de candidatos
# (debug/select) a claim que (a) esta no primary e (b) contem as
# palavras esperadas — o pin novo e essa claim
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json

function NormPt($s) {
    $s = $s.ToLower()
    $s = $s -replace "[áàãâ]", "a" -replace "[éê]", "e" -replace "í", "i" -replace "[óõô]", "o" -replace "ú", "u" -replace "ç", "c"
    return $s
}

$quebrados = @("g05","g10","g12","g13","g14","g16")
foreach ($sid in $quebrados) {
    $s = $g | Where-Object { $_.id -eq $sid }
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=25")
    $primary = @($r.primary)
    $esperadas = @($s.esperadas | ForEach-Object { NormPt $_ })
    ""
    "===== $($s.id) :: $($s.pergunta)"
    "esperadas: [$(($s.esperadas) -join ',')]"
    "primary: $($primary -join ',')"
    "candidatos com esperadas no texto (ordem do ranking fundido):"
    foreach ($k in $r.candidatos) {
        $c = try { (Invoke-RestMethod ("http://127.0.0.1:8642/v1/claims?id=" + $k.id) -ErrorAction Stop).claim } catch { $null }
        if (-not $c) { continue }
        $cn = NormPt $c
        $hits = @($esperadas | Where-Object { $cn -like "*$_*" })
        if ($hits.Count -gt 0) {
            $inP = if ($primary -contains $k.id) { "NO_PRIMARY(pos {0})" -f ([array]::IndexOf($primary, $k.id)) } else { "fora" }
            "  #{0} {1} hits=[{2}] {3}" -f $k.rank, $k.id, ($hits -join ","), $inP
        }
    }
}
