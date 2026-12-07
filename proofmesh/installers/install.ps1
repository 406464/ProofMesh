#requires -Version 5.1
$ErrorActionPreference = 'Stop'
$origin = '__ORIGIN__'
if ($env:OS -ne 'Windows_NT') { throw 'Use install.sh on Linux.' }
$python = Get-Command py.exe -CommandType Application -ErrorAction SilentlyContinue
$pyArgs = @('-3')
if (-not $python) {
    $python = Get-Command python.exe -CommandType Application
    $pyArgs = @()
}
& $python.Source @pyArgs -c 'import sys; sys.exit(sys.version_info < (3,11))'
if ($LASTEXITCODE -ne 0) { throw 'Python 3.11+ required.' }
$archive = Join-Path ([IO.Path]::GetTempPath()) ("proofmesh-" + [guid]::NewGuid().ToString('N') + ".pyz")
try {
    Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -Uri "$origin/client.pyz" -OutFile $archive
    & $python.Source @pyArgs -I $archive install $origin
    if ($LASTEXITCODE -ne 0) { throw "ProofMesh setup exited with code $LASTEXITCODE." }
} finally {
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive }
}
