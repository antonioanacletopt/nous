# Refinar a analise: dentro de cada grupo neo4j_id, os textos sao
# iguais (duplicado puro) ou diferentes (versoes — manter o mais novo)?
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000"
$lines = @($v.claims)

function NormPt($s) {
    $s = $s.ToLower()
    $s = $s -replace "[áàãâ]", "a" -replace "[éê]", "e" -replace "í", "i" -replace "[óõô]", "o" -replace "ú", "u" -replace "ç", "c"
    return $s
}

$parsed = foreach ($l in $lines) {
    $id = if ($l -match '^\[(c\d+)\]') { [int]($Matches[1].Substring(1)) } else { $null }
    $nid = if ($l -match '"neo4j_id":"([0-9a-f-]+)"') { $Matches[1] } else { $null }
    # texto: entre o fecho dos attrs ] e o primeiro marcador de metadata
    $t = if ($l -match '\[atr: \{.*?\}\] (.*)$') { $Matches[1] } else { "" }
    # cortar marcadores de metadata do fim ([sens:..] [criado:..])
    $t = ($t -replace '\[sens:.*$', '').Trim()
    [pscustomobject]@{ id = $id; nid = $nid; texto = $t; criado = if ($l -match '\[criado: ([^\]]+)\]') { $Matches[1] } else { "" } }
}

$grupos = $parsed | Where-Object { $_.nid } | Group-Object nid
$multi = $grupos | Where-Object { $_.Count -gt 1 }
"grupos multi: $($multi.Count)"

$puros = 0; $versionados = 0; $claimsAPerar = 0; $claimsASuperseder = 0
$exemplosVersionados = @()
foreach ($g in $multi) {
    $textoChave = ($g.Group | ForEach-Object { NormPt $_.texto }) | Select-Object -Unique
    if ($textoChave.Count -eq 1) {
        $puros++
        $claimsAPerar += ($g.Count - 1)
    } else {
        $versionados++
        # manter o mais novo por criado (ou id)
        $ordenadas = $g.Group | Sort-Object { $_.criado } -Descending
        $claimsASuperseder += ($g.Count - 1)
        if ($exemplosVersionados.Count -lt 5) {
            $exemplosVersionados += ("  nid={0}: " -f $g.Name) + (($g.Group | ForEach-Object { "{0}(criado {1})" -f $_.id, $_.criado }) -join " | ")
        }
    }
}
"DUPLICADOS PUROS (mesmo texto): $puros grupos -> apagar $claimsAPerar claims"
"VERSIONADOS (texto diferente): $versionados grupos -> superseder $claimsASuperseder claims"
"total a remover do pool vivo: $($claimsAPerar + $claimsASuperseder)"
"grafo final: $($lines.Count - $claimsAPerar - $claimsASuperseder)"
""
"exemplos versionados:"
$exemplosVersionados
