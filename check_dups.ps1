# Medir a escala real dos duplicados no grafo: por neo4j_id e por
# texto normalizado (a chave do dedupe da migracao)
$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000"
$lines = @($v.claims)
"total: $($lines.Count)"

function NormPt($s) {
    $s = $s.ToLower()
    $s = $s -replace "[áàãâ]", "a" -replace "[éê]", "e" -replace "í", "i" -replace "[óõô]", "o" -replace "ú", "u" -replace "ç", "c"
    return $s
}

# extrair: id, neo4j_id (do attrs), tipo, texto (ate ao primeiro ' [sens:')
$parsed = foreach ($l in $lines) {
    $id = if ($l -match '^\[(c\d+)\]') { $Matches[1] } else { $null }
    $nid = if ($l -match '"neo4j_id":"([0-9a-f-]+)"') { $Matches[1] } else { $null }
    $tipo = if ($l -match '\[tipo: (\w+)\]') { $Matches[1] } else { "?" }
    $t = $l
    if ($t -match '\[sens: \w+\]') { $t = $t.Substring(0, $t.IndexOf('[sens:')) }
    [pscustomobject]@{ id = $id; nid = $nid; tipo = $tipo; texto = $t }
}
"parseadas: $($parsed.Count)"

# 1) duplicados por neo4j_id
$byNid = $parsed | Where-Object { $_.nid } | Group-Object nid | Where-Object { $_.Count -gt 1 }
"grupos com mesmo neo4j_id (>1): $($byNid.Count)  | claims envolvidas: $(($byNid | ForEach-Object { $_.Count } | Measure-Object -Sum).Sum)"

# 2) duplicados por texto normalizado (so as claims com mesmo tipo,
#    para nao acusar falsos positivos entre kinds diferentes)
$byText = $parsed | Group-Object { (NormPt $_.texto) + "|" + $_.tipo } | Where-Object { $_.Count -gt 1 }
"grupos com mesmo texto+tipo (>1): $($byText.Count)  | claims envolvidas: $(($byText | ForEach-Object { $_.Count } | Measure-Object -Sum).Sum)"

"--- grupos por neo4j_id (top 30):"
$byNid | Sort-Object Count -Descending | Select-Object -First 30 | ForEach-Object {
    $ids = ($_.Group | ForEach-Object { $_.id }) -join ","
    $tipos = ($_.Group | ForEach-Object { $_.tipo }) -join ","
    "  nid={0} {1} claims [{2}] tipos={3}" -f $_.Name, $_.Count, $ids, $tipos
}

"--- top 20 grupos por texto+tipo (mais claims):"
$byText | Sort-Object Count -Descending | Select-Object -First 20 | ForEach-Object {
    $ids = ($_.Group | ForEach-Object { $_.id }) -join ","
    $amostra = $_.Group[0].texto
    if ($amostra.Length -gt 90) { $amostra = $amostra.Substring(0, 90) }
    "{0} claims [{1}] tipo={2} :: {3}" -f $_.Count, $ids, $_.Group[0].tipo, $amostra
}
