# Duplex: gets the duplex program of the broker's version and runs it. It shows every change and asks before
# making it.
& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'
  $kept = Join-Path $HOME '.duplex-chat\computer\duplex.exe'
  $dir = Join-Path ([IO.Path]::GetTempPath()) ('duplex-' + [guid]::NewGuid())
  New-Item -ItemType Directory -Path $dir | Out-Null
  try {
    $have = ''
    if (Test-Path $kept) { try { $have = & $kept --version } catch { } }
    if ('@ACTION@' -eq 'disconnect' -and -not (Test-Path $kept)) {
      Write-Host 'This computer was not connected to Duplex with its command, so there is nothing to remove.'
      return
    }
    if ('@ACTION@' -eq 'disconnect' -or $have -eq 'duplex @VERSION@') {
      Copy-Item $kept "$dir\duplex.exe"
    } else {
      if ($env:PROCESSOR_ARCHITECTURE -eq 'x86') { throw 'There is no duplex program for 32-bit Windows.' }
      [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
      $file = 'duplex-x86_64-pc-windows-msvc.zip'
      try {
        Invoke-WebRequest -UseBasicParsing -Uri '@RELEASE@/SHA256SUMS' -OutFile "$dir\SHA256SUMS"
        Invoke-WebRequest -UseBasicParsing -Uri "@RELEASE@/$file" -OutFile "$dir\$file"
      } catch {
        throw "The duplex program could not be downloaded from @RELEASE@, so nothing was changed. When Duplex was updated within the last hour, its files may not be there yet: try again later. ($($_.Exception.Message))"
      }
      $sum = (Get-FileHash "$dir\$file" -Algorithm SHA256).Hash.ToLower()
      if (-not (Select-String -Path "$dir\SHA256SUMS" -Pattern "^$sum [ *]$file`$" -Quiet)) { throw 'The download did not match its checksum, so it was not run.' }
      Expand-Archive "$dir\$file" $dir -Force
    }
    & "$dir\duplex.exe" @ACTION@ @ARGS@
  } catch {
    Write-Host "It did not work: $($_.Exception.Message)"
    $global:LASTEXITCODE = 1
  } finally {
    Remove-Item -Recurse -Force $dir
  }
}
