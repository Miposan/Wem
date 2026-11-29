# Generates frontend protocol types. With -Check, the generated dirs must match HEAD.
# ASCII only: Windows PowerShell 5.1 reads a BOM-less UTF-8 file as ANSI, and Chinese
# inside string literals then breaks the parser (comments survive, strings do not).
param([switch]$Check)

$ErrorActionPreference = "Stop"
$crate = Split-Path -Parent $PSScriptRoot      # wem-rs
$root = Split-Path -Parent $crate              # repo root, where git lives

Push-Location $crate
try {
    & cargo run -q -p wem-protocol --bin gen-ts -- `
        ..\wem-web\src\renderer\src\api\generated `
        ..\wem-vscode\src\webview-ui\generated
    if ($LASTEXITCODE -ne 0) { throw "gen-ts failed (exit $LASTEXITCODE)" }
}
finally {
    Pop-Location
}

if ($Check) {
    # Compare against HEAD, with repo-relative paths. The old version ran git inside
    # wem-rs with "..\wem-web\..." pathspecs, which matched no files, so it always passed.
    & git -C $root diff --exit-code HEAD -- `
        wem-web/src/renderer/src/api/generated `
        wem-vscode/src/webview-ui/generated
    if ($LASTEXITCODE -ne 0) {
        throw "generated types differ from HEAD: run scripts\gen-ts.ps1 and commit the result"
    }
}
