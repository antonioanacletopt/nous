# ler o texto de claims (evidencia antes do fix do g04):
# as anchors dos dominantes contem os keywords esperados?
$ids = "c7280","c1500","c7973"
foreach ($i in $ids) {
    $r = Invoke-RestMethod ("http://127.0.0.1:8642/v1/claims?id=" + $i) -TimeoutSec 20
    Write-Output ("----- " + $i + " -----")
    Write-Output $r.claim
}
