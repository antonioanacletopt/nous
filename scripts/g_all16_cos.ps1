# medida completa: as 16 amostras do golden — rels do primary +
# cosines da anchor (primary[0]) vs as restantes. Previsao do efeito
# de baixar ANCHOR_SIM antes de tocar no codigo.
$base = "C:\Users\voce\source\AI - Studies\nous"
$g = Get-Content "$base\data\golden.json" -Raw | ConvertFrom-Json
$out = @()
foreach ($id in "g01","g02","g03","g04","g05","g06","g07","g08","g09","g10","g11","g12","g13","g14","g15","g16") {
    $s = $g | Where-Object { $_.id -eq $id }
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=40") -TimeoutSec 120
    $p = @($r.primary)
    $relmap = @{}
    foreach ($cand in $r.candidatos) {
        if ($cand.in_primary) {
            $relmap[$cand.id] = $cand.rel
        }
    }
    $rel0 = $relmap[$p[0]]
    $rel1 = if ($p.Count -ge 2) { $relmap[$p[1]] } else { 0 }
    $dom = if ($p.Count -ge 2 -and $rel0 -gt (1.5 * $rel1)) { "SIM" } else { "nao" }
    $out += "===== $id : primary (" + $p.Count + ") dominancia=" + $dom + " (rel " + $rel0 + " vs " + $rel1 + ")"
    if ($p.Count -ge 2) {
        $anchor = $p[0]
        $rest = $p | Select-Object -Skip 1
        foreach ($x in $rest) {
            try {
                $c = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/cosine?id_a=" + $anchor + "&id_b=" + $x) -TimeoutSec 60
                $out += ("    {0} x {1} : {2}" -f $anchor, $x, $c.cos)
            } catch {
                $out += ("    {0} x {1} : ERRO" -f $anchor, $x)
            }
        }
    }
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g_all16_cos.txt"
$out | Out-Host
