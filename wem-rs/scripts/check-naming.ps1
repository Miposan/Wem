# Checks the two machine-checkable naming rules from CLAUDE.md (51, 52):
# no information-free suffixes (Data / Manager / Helper / Util / Impl / Processor)
# and no Dto / Wire / Inner / Entity suffixes used to tell two shapes apart.
# ASCII only: Windows PowerShell 5.1 reads a BOM-less file as ANSI and would choke on Chinese.
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\crates')).Path
$forbidden = @('Data', 'Manager', 'Helper', 'Util', 'Utils', 'Impl', 'Processor', 'Dto', 'Wire', 'Inner', 'Entity')
# Deliberate exceptions. ContextManager owns the state of one run (entries, usage,
# compaction status, effective view); every method maintains that state, and no
# noun names it better without inventing one. Owner's call, recorded here so the
# exception is visible instead of silently passing.
$exempt = @('ContextManager')
$pattern = '^\s*pub (struct|enum|trait|type) ([A-Za-z0-9_]+)'

$hits = @()
Get-ChildItem -Path $root -Recurse -File -Filter *.rs |
    Where-Object { $_.FullName -notmatch '\\target\\' } |
    ForEach-Object {
        $relative = $_.FullName.Substring($root.Length + 1)
        Select-String -Path $_.FullName -Pattern $pattern | ForEach-Object {
            $name = $_.Matches[0].Groups[2].Value
            if ($exempt -contains $name) { return }
            foreach ($suffix in $forbidden) {
                if ($name.EndsWith($suffix)) {
                    $hits += ('{0}:{1}  {2} (forbidden suffix: {3})' -f $relative, $_.LineNumber, $name, $suffix)
                    break
                }
            }
        }
    }

$hits = $hits | Sort-Object -Unique
if ($hits.Count -gt 0) {
    $hits
    ''
    ('{0} violation(s) of naming rules 51 / 52' -f $hits.Count)
    exit 1
}

'check-naming: ok'
