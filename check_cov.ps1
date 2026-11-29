# Cobertura de termos de conteudo: que fracao dos tokens de conteudo
# da pergunta aparece no grafo (matching por fronteira de palavra).
# Medir se isto separa o g15 (tema ausente) do resto (tema presente).
$stop = @("que","e","a","o","as","os","de","da","do","das","dos","em","no","na","nos","nas","ao","aos","pelo","pela","por","com","sem","para","pra","sob","sobre","contra","entre","como","qual","quais","onde","quanto","quanta","quantos","quantas","quem","cujo","cua","seu","sua","seus","suas","meu","minha","meus","minhas","teu","tua","teus","tuas","ele","ela","eles","elas","voce","voces","ha","ter","tem","estao","esta","foi","foram","ser","sao","se","ja","ainda","so","mais","menos","muito","muita","muitos","muitas","tambem","nao","sim","entao","mas","ou","porque","posso","pode","sei","o","eu","tu","qual")

function NormPt($s) {
    $s = $s.ToLower()
    $s = $s -replace "[áàãâ]","a" -replace "[éê]","e" -replace "í","i" -replace "[óõô]","o" -replace "ú","u" -replace "ç","c"
    return $s
}

$v = Invoke-RestMethod "http://127.0.0.1:8642/v1/claims?limit=100000"
$big = (@($v.claims) | ForEach-Object { NormPt $_ }) -join " "

$g = Get-Content "data\golden.json" -Raw | ConvertFrom-Json
foreach ($s in $g) {
    $nq = NormPt $s.pergunta
    $toks = $nq -split "[^a-z0-9]+" | Where-Object { $_ -and $_.Length -ge 2 -and ($stop -notcontains $_) }
    $toks = @($toks | Select-Object -Unique)
    $found = 0
    $miss = @()
    foreach ($t in $toks) {
        if ($big -match ("(?<![a-z0-9])" + [regex]::Escape($t) + "(?![a-z0-9])")) { $found++ } else { $miss += $t }
    }
    $cov = if ($toks.Count -gt 0) { [math]::Round($found / $toks.Count, 2) } else { 0 }
    "{0}: cov={1} ({2}/{3}) faltam=[{4}]" -f $s.id, $cov, $found, $toks.Count, ($miss -join ",")
}
