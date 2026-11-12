$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
try {
    cargo run -p wem-protocol --bin gen-ts -- `
        ..\wem-web\src\renderer\src\api\generated `
        ..\wem-vscode\src\webview-ui\generated
    git diff --exit-code -- `
        ..\wem-web\src\renderer\src\api\generated `
        ..\wem-vscode\src\webview-ui\generated
}
finally {
    Pop-Location
}
