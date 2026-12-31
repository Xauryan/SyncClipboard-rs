$ErrorActionPreference = "Stop"
Push-Location "$PSScriptRoot/../.."
try {
    cargo build --locked --release -p scd -p sc-server -p sc-ui-win -p sc-worker
    if ($LASTEXITCODE -ne 0) { throw "Rust build failed" }
    $files = @("scd", "sc-server", "sc-worker", "sc-ui-win") |
        ForEach-Object { "target/release/$_.exe" }
    Compress-Archive -Path $files -DestinationPath target/syncclipboard-windows-x86_64.zip -Force
} finally {
    Pop-Location
}
