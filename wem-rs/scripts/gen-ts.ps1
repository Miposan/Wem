# 生成前端协议类型；-Check 生成后要求生成目录没有 diff（CI / 提交前用）
param([switch]$Check)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
try {
    cargo run -p wem-protocol --bin gen-ts -- `
        ..\wem-web\src\renderer\src\api\generated `
        ..\wem-vscode\src\webview-ui\generated
    if ($Check) {
        git diff --exit-code -- `
            ..\wem-web\src\renderer\src\api\generated `
            ..\wem-vscode\src\webview-ui\generated
    }
}
finally {
    Pop-Location
}
