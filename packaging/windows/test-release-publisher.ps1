# Synthetic subject names only. No installer or certificate store is needed.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/release-publisher.ps1"

function New-TestPublisher([string]$Name) {
  $subject = [System.Security.Cryptography.X509Certificates.X500DistinguishedName]::new($Name)
  return [pscustomobject]@{ SubjectName = $subject }
}

$desktop = New-TestPublisher 'CN=Desktop, O="6529 Collection LLC", C=US'
$node = New-TestPublisher 'O=OpenJS Foundation, CN=Node'
if (-not (Test-ReleasePublisher $desktop)) { throw 'Expected the Desktop publisher by default' }
if (-not (Test-ReleasePublisher $node Node)) { throw 'Expected the Node.js publisher' }
if (Test-ReleasePublisher $node Desktop) { throw 'Node.js publisher accepted for Desktop' }
if (Test-ReleasePublisher $desktop Node) { throw 'Desktop publisher accepted for Node.js' }
if (Test-ReleasePublisher $null) { throw 'Missing publisher accepted' }
foreach ($name in @(
  'CN=6529 Collection LLC',
  'CN=Desktop, O=Example Publisher',
  'CN=Desktop, O=6529 Collection LLC Services',
  'CN=Desktop, O=6529 Collection LLC, O=Example Publisher'
)) {
  $other = New-TestPublisher $name
  if (Test-ReleasePublisher $other) { throw 'Unexpected Desktop publisher accepted' }
  if (Test-ReleasePublisher $other Node) { throw 'Unexpected Node.js publisher accepted' }
}
Write-Output 'Windows release publisher checks passed'
