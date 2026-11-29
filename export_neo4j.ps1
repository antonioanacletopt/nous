# Exportar o Neo4j em lotes com paginacao. Fix: ConvertFrom-Json
# -AsHashtable (as properties dos nodes tem keys com casing misto
# — "name" e "Name" — e o PS7 falha sem o switch).
param(
    [string]$OutputDir = "data\neo4j_export_2"
)

$cred = New-Object PSCredential("neo4j", (ConvertTo-SecureString "AdminPass_ChangeMe_123" -AsPlainText -Force))
$uri = "http://localhost:7474/db/neo4j/tx/commit"
$PAGE = 500

function Invoke-Neo4j([string]$cql) {
    $body = @{ statements = @(@{ statement = $cql }) } | ConvertTo-Json -Depth 5
    $resp = Invoke-WebRequest -Uri $uri -Method Post -Body $body -ContentType "application/json" -TimeoutSec 300 -Credential $cred -AllowUnencryptedAuthentication
    if ($resp.StatusCode -ne 200) {
        throw "Neo4j HTTP $($resp.StatusCode): " + $resp.Content.Substring(0, [Math]::Min(300, $resp.Content.Length))
    }
    $json = $resp.Content | ConvertFrom-Json -AsHashtable
    if ($json["results"] -and $json["results"][0]["errors"]) {
        throw "Neo4j cypher error: " + ($json["results"][0]["errors"] | ConvertTo-Json -Depth 4 -Compress)
    }
    # NB: o row[2] (props) e um OrderedHashtable — NAO fazer foreach
    # no row (iterava as keys do hashtable em vez dos indices).
    # Devolver [id, labels, props] como array simples de 3 elementos.
    $rows = [System.Collections.ArrayList]::new()
    if ($json["results"] -and $json["results"][0]["data"]) {
        foreach ($d in $json["results"][0]["data"]) {
            $row = $d["row"]
            # forçar array de 3 elementos (o @() unpacka arrays de 1
            # elemento e o += flattena — [object[]]@() evita)
            [void]$rows.Add([object[]]@($row[0], $row[1], $row[2]))
        }
    }
    return $rows
}

function Export-Paged([string]$where, [string]$tag) {
    $rows = [System.Collections.ArrayList]::new()
    $skip = 0
    while ($true) {
        $cql = "MATCH (n) WHERE ($where) RETURN elementId(n) AS id, labels(n) AS labels, properties(n) AS props ORDER BY elementId(n) SKIP $skip LIMIT $PAGE"
        $batch = Invoke-Neo4j $cql
        if ($batch.Count -eq 0) { break }
        foreach ($r in $batch) { [void]$rows.Add($r) }
        $skip += $PAGE
        if ($batch.Count -lt $PAGE) { break }
        Write-Host "  ${tag}: ${skip}..." -ForegroundColor DarkCyan
    }
    return $rows
}

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$allNodes = [System.Collections.ArrayList]::new()

$groups = @(
    @("community", "n:Community OR n:CommunityReport"),
    @("learning",  "n:Learning"),
    @("preference","n:Preference"),
    @("twotier",   "n:TwoTierContent OR n:OpencodeSession"),
    @("padroes",   "n:Feature OR n:Assumption OR n:AnalysisFinding OR n:Project OR n:CodingStandard OR n:DesignRule OR n:LintRule OR n:SonarRule OR n:Policy OR n:ArchitectureDecision OR n:Decision"),
    @("regras",    "n:TaskRule OR n:GateRule OR n:SystemInstruction OR n:Routine OR n:KnowledgeItem OR n:Document OR n:Playbook OR n:Repository OR n:Session"),
    @("entidades", "n:Entity OR n:LearnedPreference OR n:GlobalPreference OR n:ProjectPreference OR n:Secret OR n:Deadline OR n:Cost OR n:Account OR n:Event")
)

foreach ($g in $groups) {
    $tag = $g[0]; $where = $g[1]
    try {
        $rows = Export-Paged $where $tag
        Write-Host "${tag} : $($rows.Count)" -ForegroundColor Cyan
        foreach ($r in $rows) {
            # props e um OrderedHashtable — serializar para JSON string
            # para o Rust (serde_json) ler sem ambiguidade
            $propsJson = if ($null -ne $r[2]) { $r[2] | ConvertTo-Json -Depth 10 -Compress } else { "{}" }
            # ArrayList.Add (nunca += com PSCustomObject: flattena)
            [void]$allNodes.Add([PSCustomObject]@{ id=$r[0]; labels=$r[1]; props=$propsJson })
        }
    } catch {
        Write-Host "${tag} : FALHOU — $($_.Exception.Message)" -ForegroundColor Red
    }
}

$allNodes | ConvertTo-Json -Depth 12 | Set-Content (Join-Path $OutputDir "neo4j_nodes.json")
Write-Host "TOTAL nodes exportados: $($allNodes.Count)" -ForegroundColor Green

# supersedes + entidades (diretos, sem paginacao)
# NB: rows de 2 colunas — acesso por indice, nunca foreach no row
$supers = Invoke-Neo4j "MATCH (w)-[:SUPERSEDES]->(l) WHERE NOT (w:CodeChunk OR l:CodeChunk) RETURN elementId(w) AS winner, elementId(l) AS loser"
$supersList = @()
foreach ($r in $supers) { $supersList += @{ winner=$r[0]; loser=$r[1] } }
$supersList | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $OutputDir "neo4j_supersedes.json")
Write-Host "supersedes: $($supers.Count)" -ForegroundColor Green

$ents = Invoke-Neo4j "MATCH (e:Entity) RETURN e.name AS name, COALESCE(e.project, '') AS project"
$entsList = @()
foreach ($r in $ents) { $entsList += @{ name=$r[0]; project=$r[1] } }
$entsList | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $OutputDir "neo4j_entities.json")
Write-Host "entidades: $($ents.Count)" -ForegroundColor Green

Write-Host "Export completo em $OutputDir" -ForegroundColor Cyan
