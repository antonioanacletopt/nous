# Verificar g15 (deve comecar por "Nao sei") e g02 (deve responder
# com wsl) no Ctx do EVAL (o caminho do oraculo; debug/ask sem
# ctx= usa o ctx do eval por defeito)
$r15 = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/ask?pergunta=" + [System.Uri]::EscapeDataString("Qual e a equipa de futebol favorita do user?"))
"g15 STATUS: $($r15.status)"
"g15 INICIO: $($r15.resposta.Substring(0, [Math]::Min(90, $r15.resposta.Length)))"
"g15 COMECA_NAO_SEI: $($r15.resposta.TrimStart().StartsWith('Nao sei'))"
"g15 IDS: $($r15.claim_ids.Count)"
""
$r02 = Invoke-RestMethod ("http://127.0.0.1:8642/v1/debug/ask?pergunta=" + [System.Uri]::EscapeDataString("Em Windows, em que ambiente de shell o user prefere trabalhar?"))
"g02 STATUS: $($r02.status)"
"g02 INICIO: $($r02.resposta.Substring(0, [Math]::Min(90, $r02.resposta.Length)))"
"g02 COMECA_NAO_SEI: $($r02.resposta.TrimStart().StartsWith('Nao sei'))"
"g02 TEM_WSL: $($r02.resposta -match '(?i)wsl')"
"g02 IDS: $($r02.claim_ids -join ',')"
