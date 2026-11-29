# diagnostico g04 (4): ids da familia "zero warnings" + ranking completo do select
function Get-Body($c) {
    $idx = $c.IndexOf("}] ")
    if ($idx -gt 0) { return $c.Substring($idx + 3) }
    return $c
}
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000" -TimeoutSec 60
$ids = @()
foreach ($c in $v.claims) {
    $b = Get-Body $c
    if ($b -match "(?i)zero (erros|warnings|defeitos|bugs)") {
        $id = ([regex]::Match($c, "^\[([^\]]+)\]").Groups[1].Value)
        $ids += $id
    }
}
"ids familia zero-warnings (" + $ids.Count + "): " + ($ids -join ',')
""
# o select completo do g04 (para inspecionar candidatos)
$g = Get-Content "C:\Users\voce\source\AI - Studies\nous\data\golden.json" -Raw | ConvertFrom-Json
$s = $g | Where-Object { $_.id -eq "g04" }
$qEnc = [System.Uri]::EscapeDataString($s.pergunta)
$r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=40") -TimeoutSec 120
$json = $r | ConvertTo-Json -Depth 6
$json | Set-Content -Encoding utf8 "$env:TEMP\g04_select.json"
"select gravado; primary: " + (($r.primary) -join ',')
# quais da familia aparecem no select (em qualquer lista)?
$found = @()
foreach ($id in $ids) {
    if ($json -match [regex]::Escape("""" + $id + """")) { $found += $id }
}
"da familia presente no json do select: " + ($found -join ',')
