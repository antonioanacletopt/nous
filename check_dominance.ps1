# Seguranca do mecanismo de dominancia (M2): para cada amostra,
# rel(primary[0]) / rel(primary[1]) e se primary[0] e o pin.
# So retrieval (sem kernel). Timeout longo: cada select reparsa a
# cache de embeds (~210 MB de JSON).
$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
foreach ($s in $g) {
    $qEnc = [System.Uri]::EscapeDataString($s.pergunta)
    try {
        $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/select?pergunta=" + $qEnc + "&limit=25") -TimeoutSec 120 -ErrorAction Stop
    } catch {
        "{0}  pin={1,-8} ERRO: {2}" -f $s.id, $s.claim, $_.Exception.Message
        continue
    }
    $prim = @($r.primary)
    if ($prim.Count -lt 2) {
        "{0}  pin={1,-8} primary<{2}  (sem dominancia possivel)" -f $s.id, $s.claim, $prim.Count
        continue
    }
    $c0 = $r.candidatos | Where-Object { $_.id -eq $prim[0] } | Select-Object -First 1
    $c1 = $r.candidatos | Where-Object { $_.id -eq $prim[1] } | Select-Object -First 1
    if (-not $c0 -or -not $c1) {
        "{0}  pin={1,-8} p0={2,-8} p1={3,-8} (rel em falta nos candidatos)" -f $s.id, $s.claim, $prim[0], $prim[1]
        continue
    }
    $r0 = $c0.rel
    $r1 = $c1.rel
    $ratio = if ($r1 -gt 0) { [math]::Round($r0 / $r1, 2) } else { 99 }
    $isPin = if ($s.claim -and $prim[0] -eq $s.claim) { "PIN" } else { "-" }
    $fire = if ($ratio -ge 1.5) { "FIRE" } else { "    " }
    "{0}  pin={1,-8} p0={2,-8} p1={3,-8} rel={4,5:N2}/{5,5:N2} ratio={6,4}  {7}  {8}" -f $s.id, $s.claim, $prim[0], $prim[1], $r0, $r1, $ratio, $fire, $isPin
}
