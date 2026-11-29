# diagnostico g04 (5): rels do primary + cosines da c17892
$g = Get-Content "C:\Users\voce\source\AI - Studies\nous\data\golden.json" -Raw | ConvertFrom-Json
$s = $g | Where-Object { $_.id -eq "g04" }
$qEnc = [System.Uri]::EscapeDataString($s.pergunta)
$r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=20") -TimeoutSec 120
$out = @()
$out += "PRIMARY: " + (($r.primary) -join ',')
$out += ""
$out += "rels (candidatos no primary):"
foreach ($cand in $r.candidatos) {
    if ($cand.in_primary) {
        $out += ("  {0}  rel={1}  sim={2}  score={3}  kind={4}" -f $cand.id, $cand.rel, $cand.sim, $cand.score, $cand.kind)
    }
}
$out += ""
$out += "cosines c17892 vs concorrentes:"
foreach ($id in "c7798","c5235","c5825","c4608","c2970","c4745") {
    try {
        $c = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/cosine?id_a=c17892&id_b=" + $id) -TimeoutSec 120
        $out += ("  c17892 x {0} : {1}" -f $id, $c.cos)
    } catch {
        $out += ("  {0} : ERRO" -f $id)
    }
}
$out | Set-Content -Encoding utf8 "$env:TEMP\g04_meas.txt"
$out | Out-Host
