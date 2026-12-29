# UNCOMMENT THESE LINES TO BUILD FROM LATEST COMMIT
# git reset --hard origin/main
# git pull

param(
    [Parameter(Mandatory=$true)]
    [string]$CERTIFICATE_PASSWORD,
    [Parameter(Mandatory=$true)]
    [string]$CERTIFICATE_PATH
)

cd app
fvm flutter clean
fvm flutter pub get
fvm dart run msix:create --certificate-path "$CERTIFICATE_PATH" --certificate-password $CERTIFICATE_PASSWORD

Move-Item -Path build/windows/x64/runner/Release/remotesend_app.msix -Destination RemoteSend-XXX-windows-x86-64.msix

cd ..

Write-Output 'Generated Signed Windows msix!'
