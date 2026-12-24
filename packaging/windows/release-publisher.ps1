# Match the organization used in test-install.ps1. Only the bundled Node.js
# runtime has a different publisher. Callers still check Authenticode validity.
function Test-ReleasePublisher {
  param(
    $SignerCertificate,
    [ValidateSet('Desktop', 'Node')][string]$Role = 'Desktop'
  )
  if ($null -eq $SignerCertificate -or $null -eq $SignerCertificate.SubjectName) {
    return $false
  }

  # Decode one relative distinguished name per line so a comma in another
  # field cannot be mistaken for the start of an organization attribute.
  $flags = [System.Security.Cryptography.X509Certificates.X500DistinguishedNameFlags]::UseNewLines
  $fields = $SignerCertificate.SubjectName.Decode($flags) -split '\r?\n'
  $organizations = @($fields | Where-Object { $_ -match '^O=' })
  if ($organizations.Count -ne 1) { return $false }
  if ($Role -eq 'Node') { return $organizations[0] -eq 'O=OpenJS Foundation' }
  return $organizations[0] -eq 'O=6529 Collection LLC'
}
