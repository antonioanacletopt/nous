# medida: para as amostras de risco, cosines da anchor (primary[0])
# vs TODAS as restantes claims do primary + rels dos in_primary.
# Decisao do limiar do 10f (ANCHOR_SIM) por medida, nao por achismo.
$base = "C:\Users\voce\source\AI - Studies\nous"
$g = Get-Content "$base\data\golden.json" -Raw | ConvertFrom-Json
$out = @()
foreach ($id in "g04", "g09", "g13", "g14", "g12") {
    $s = $g | Where-Object { $_.id -eq $id }
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=40") -TimeoutSec 120
    $p = @($r.primary)
    $out += "===== $id : primary (" + $p.Count + "): " + ($p -join ',')
    $relmap = @{}
    foreach ($cand in $r.candidatos) {
        if ($cand.in_primary) {
            $relmap[$cand.id] = ("rel={0} sim={1} score={2} kind={3}" -f $cand.rel, $cand.sim, $cand.score, $cand.kind)
        }
    }
    foreach ($x in $p) {
        $out += ("  " + $x + " : " + ($relmap[$x]))
    }
    if ($p.Count -ge 2) {
        $anchor = $p[0]
        $rest = $p | Select-Object -Skip 1
        $out += ("  -- cosines da anchor " + $anchor + ":")
        foreach ($x in $rest) {
            try {
                $c = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/cosine?id_a=" + $anchor + "&id_b=" + $x) -TimeoutSec 60
                $out += ("    {0} x {1} : {2}" -f $anchor, $x, $c.cos)
            } catch {
                $out += ("    {0} x {1} : ERRO {2}" -f $anchor, $x, $_.Exception.Message)
            }
        }
    }
    $out += ""
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g04_cos_all.txt"
$out | Out-Host
