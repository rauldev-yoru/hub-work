<#
.SYNOPSIS
  Static checks for the Windows PowerShell scripts under deploy/windows (CI).

.DESCRIPTION
  Runs with pwsh 7 (GitHub ubuntu runners) or Windows PowerShell 5.1:
  - every *.ps1 parses without errors
  - no PowerShell 7-only syntax (??, ??=, ?., ?[], ternary ?:, && / ||),
    because the scripts must run on the stock Windows PowerShell 5.1
  - files are ASCII, or UTF-8 with BOM (5.1 reads BOM-less files as ANSI)
#>
param([string]$Root = (Join-Path $PSScriptRoot '.'))

$ErrorActionPreference = 'Stop'
$ps7Only = @('QuestionQuestion', 'QuestionQuestionEquals', 'QuestionDot', 'QuestionLBracket', 'AndAnd', 'OrOr')
$bad = 0
$files = @(Get-ChildItem -LiteralPath $Root -Recurse -Filter *.ps1 -File)
foreach ($f in $files) {
    $tokens = $null; $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$tokens, [ref]$errors)
    foreach ($e in $errors) {
        Write-Output ("{0}:{1}: parse error: {2}" -f $f.FullName, $e.Extent.StartLineNumber, $e.Message)
        $bad++
    }
    foreach ($t in $tokens) {
        if ($ps7Only -contains [string]$t.Kind) {
            Write-Output ("{0}:{1}: PowerShell 7-only operator '{2}'" -f $f.FullName, $t.Extent.StartLineNumber, $t.Text)
            $bad++
        }
    }
    $ternary = $ast.FindAll({ param($n) $n.GetType().Name -eq 'TernaryExpressionAst' }, $true)
    foreach ($n in $ternary) {
        Write-Output ("{0}:{1}: PowerShell 7-only ternary operator" -f $f.FullName, $n.Extent.StartLineNumber)
        $bad++
    }
    $bytes = [System.IO.File]::ReadAllBytes($f.FullName)
    $bom = ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)
    if (-not $bom) {
        for ($i = 0; $i -lt $bytes.Length; $i++) {
            if ($bytes[$i] -gt 127) {
                Write-Output ("{0}: non-ASCII byte at offset {1} without a UTF-8 BOM" -f $f.FullName, $i)
                $bad++
                break
            }
        }
    }
}
Write-Output ("checked {0} file(s), {1} problem(s)" -f $files.Count, $bad)
if ($bad -gt 0) { exit 1 }
exit 0
