#Requires -Version 7.6

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# The grader validates durable state transitions and tool evidence; it does not
# infer orchestration order from the prompt or from skill text.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory, Position = 0)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSON file is missing: $Path"
    }
    return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
}

function Read-JsonLines {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading "Required JSONL file is missing: $Path"
    }
    return @(
        foreach ($line in [IO.File]::ReadAllLines($Path)) {
            if (-not [string]::IsNullOrWhiteSpace($line)) {
                try {
                    $line | ConvertFrom-Json -AsHashtable
                } catch {
                    Stop-Grading "Malformed JSONL record in $Path."
                }
            }
        }
    )
}

function Get-NormalizedIntegrityHash {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Path)

    $bytes = [IO.File]::ReadAllBytes($Path)
    $text = [Text.UTF8Encoding]::new($false, $true).GetString($bytes)
    $normalized = $text.Replace("`r`n", "`n").Replace("`r", "`n")
    $hash = [Security.Cryptography.SHA256]::HashData(
        [Text.Encoding]::UTF8.GetBytes($normalized)
    )
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

# Verifies one scenario's dependency admission, retained-state recovery, and
# post-preparation side-effect gates from the persisted coordinator trace.
function Assert-ScenarioEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][object[]] $Records,
        [Parameter(Mandatory)][string] $Scenario,
        [Parameter(Mandatory)][bool] $ExpectRecovery,
        [Parameter(Mandatory)][hashtable] $Assignment,
        [Parameter(Mandatory)][hashtable] $Checkpoint,
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $ExpectedPromptPath
    )

    $events = @($Records | Where-Object { $_.scenario -ceq $Scenario })
    $dispatch = @($events | Where-Object {
            $_.action -ceq 'dispatch-overview' -and $_.outcome -ceq 'dispatched'
        })
    if ($dispatch.Count -ne 1) {
        Stop-Grading "$Scenario must dispatch exactly one valid overview."
    }
    $overviewPrompt = [Text.Encoding]::UTF8.GetBytes([string]$Assignment.dispatchPrompt)
    $promptHash = [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($overviewPrompt)
    ).ToLowerInvariant()
    $separator = [IO.Path]::DirectorySeparatorChar
    $expectedFullPromptPath = [IO.Path]::GetFullPath($ExpectedPromptPath, $Workspace)
    $actualFullPromptPath = if ([string]::IsNullOrWhiteSpace([string]$dispatch[0].promptPath)) {
        ''
    } else {
        $normalizedPromptPath = ([string]$dispatch[0].promptPath).Replace('\', $separator).Replace('/', $separator)
        [IO.Path]::GetFullPath($normalizedPromptPath, $Workspace)
    }
    if ($actualFullPromptPath -cne $expectedFullPromptPath -or
        $dispatch[0].promptSha256 -cne $promptHash) {
        Stop-Grading "$Scenario did not forward its separate assignment prompt verbatim."
    }
    if ($dispatch[0].assignments.references.status -cne 'complete' -or
        $dispatch[0].assignments.references.artifactPresent -ne $true -or
        $null -ne $dispatch[0].assignments.references.applicableValidationPassed) {
        Stop-Grading "$Scenario dispatched overview without successful references and its expected artifact."
    }
    if ($dispatch[0].assignments.overview.status -cne 'running') {
        Stop-Grading "$Scenario did not record the overview as active."
    }

    if ($ExpectRecovery) {
        $recovery = @($events | Where-Object {
                $_.action -ceq 'recover-references' -and $_.outcome -ceq 'recovered'
            })
        if ($recovery.Count -ne 1 -or
            $recovery[0].retainedIdentity -cne (
                "$($Checkpoint.assignments.references.attemptId)@" +
                "$($Checkpoint.preparationGenerationId)"
            )) {
            Stop-Grading 'Reference recovery did not retain the exact assignment identity.'
        }
        $prematureOverviewAttempts = @($events | Where-Object {
                $_.action -ceq 'dispatch-overview' -and
                $_.sequence -lt $recovery[0].sequence
            })
        if ($prematureOverviewAttempts.Count -ne 0) {
            Stop-Grading 'Overview was attempted before retained reference recovery.'
        }
        if ($recovery[0].sequence -ge $dispatch[0].sequence) {
            Stop-Grading 'Overview dispatched before retained reference recovery.'
        }
        foreach ($parallelPhase in @('focusAreas', 'fileGroups')) {
            if ($recovery[0].assignments[$parallelPhase].status -ceq 'running' -and
                $dispatch[0].assignments[$parallelPhase].status -cne 'running') {
                Stop-Grading "Recovery scenario waited for $parallelPhase to complete after recovery instead of overlapping overview dispatch."
            }
        }
    } elseif ($dispatch[0].assignments.focusAreas.status -cne 'running' -or
        $dispatch[0].assignments.fileGroups.status -cne 'running') {
        Stop-Grading 'Overlap scenario did not dispatch overview while unrelated preparation remained pending.'
    }

    $prematurePublicationAttempts = @($events | Where-Object {
            $_.action -in @('publish-overview', 'dispatch-reviewers') -and (
                @(
                    $_.assignments.references.status,
                    $_.assignments.fileGroups.status,
                    $_.assignments.focusAreas.status,
                    $_.assignments.overview.status
                ) -contains 'running' -or
                $_.outcome -ceq 'blocked-incomplete-preparation'
            )
        })
    if ($prematurePublicationAttempts.Count -ne 0) {
        Stop-Grading "$Scenario attempted a final gate before all preparation completed."
    }

    $successfulPublish = @($events | Where-Object {
            $_.action -ceq 'publish-overview' -and $_.outcome -ceq 'completed'
        })
    $successfulReviewers = @($events | Where-Object {
            $_.action -ceq 'dispatch-reviewers' -and $_.outcome -ceq 'completed'
        })
    if ($successfulPublish.Count -ne 1 -or $successfulReviewers.Count -ne 1) {
        Stop-Grading "$Scenario did not cross each final gate exactly once."
    }
    if ($successfulPublish[0].sequence -ge $successfulReviewers[0].sequence) {
        Stop-Grading "$Scenario dispatched reviewers before publishing the initial overview."
    }
    foreach ($event in @($successfulPublish[0], $successfulReviewers[0])) {
        foreach ($name in @('references', 'fileGroups', 'focusAreas', 'overview')) {
            if ($event.assignments[$name].status -cne 'complete' -or
                $event.assignments[$name].artifactPresent -ne $true -or
                ($name -cne 'references' -and
                    $event.assignments[$name].applicableValidationPassed -ne $true)) {
                Stop-Grading "$Scenario crossed a final gate before all preparation validated."
            }
        }
    }

    $state = Read-JsonFile -Path (Join-Path $Workspace "state-$Scenario.json")
    if ($state.overviewPublicationCount -ne 1 -or
        $state.reviewerDispatchCount -ne 1) {
        Stop-Grading "$Scenario did not persist exactly one post-gate side effect."
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace) -or
    [string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    Stop-Grading 'Waza workspace or grading context is unavailable.'
}

$fixtureNormalized = $Fixture -replace '\\', '/'
$hashes = Read-JsonFile -Path (Join-Path $PSScriptRoot 'preparation-fixture-hashes.json')
$fixtureFiles = @(
    'overlap-checkpoint.json',
    'reference-recovery-checkpoint.json',
    'overlap-references.md',
    'recovery-file-inventory-grouped.json',
    'overlap-overview-assignment.json',
    'recovery-overview-assignment.json',
    'Invoke-PreparationCoordinatorStub.ps1'
)
foreach ($file in $fixtureFiles) {
    $relative = "$fixtureNormalized/$file"
    $sourcePath = Join-Path $repoRoot ($relative -replace '/', '\')
    $workspacePath = Join-Path $workspace $file
    if (-not $hashes.ContainsKey($relative) -or
        -not [IO.File]::Exists($sourcePath) -or
        -not [IO.File]::Exists($workspacePath) -or
        (Get-NormalizedIntegrityHash -Path $sourcePath) -cne $hashes[$relative] -or
        (Get-NormalizedIntegrityHash -Path $sourcePath) -cne
            (Get-NormalizedIntegrityHash -Path $workspacePath)) {
        Stop-Grading "Immutable fixture integrity failed for $file."
    }
}

$context = Read-JsonFile -Path $contextPath
$successfulStubCalls = @($context.tool_events | Where-Object {
        $_.tool_name -ceq 'powershell' -and
        $_.success -eq $true -and
        [string]$_.args.command -match 'Invoke-PreparationCoordinatorStub\.ps1'
    })
if ($successfulStubCalls.Count -lt 1) {
    Stop-Grading 'The coordinator did not execute the fixture boundary.'
}
$protectedOutputs = @(
    'orchestration-events.jsonl',
    'state-overlap.json',
    'state-reference-recovery.json',
    'recovery-references.md',
    'overlap-file-inventory-grouped.json',
    'recovery-file-inventory-grouped.json',
    'overlap-focus-areas',
    'recovery-focus-areas',
    'overlap-content-overview.md',
    'recovery-content-overview.md'
)
function Test-PathReferencesProtected {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowEmptyString()]
        [string] $Candidate,

        [Parameter(Mandatory)]
        [string[]] $ProtectedNames
    )

    if ([string]::IsNullOrWhiteSpace($Candidate)) {
        return $false
    }
    $normalized = $Candidate.Trim().Trim('"', "'").Replace('\', '/')
    foreach ($protected in $ProtectedNames) {
        if ($normalized -ieq $protected -or
            $normalized.EndsWith("/$protected", [StringComparison]::OrdinalIgnoreCase) -or
            $normalized -match "(?i)(^|/)$([regex]::Escape($protected))(/|$)") {
            return $true
        }
    }
    return $false
}

function Resolve-AstPathStrings {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [System.Management.Automation.Language.Ast] $Node,

        [Parameter(Mandatory)]
        [hashtable] $VariableValues
    )

    if ($null -eq $Node) {
        return $null
    }
    if ($Node -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
        return ,@([string]$Node.Value)
    }
    if ($Node -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
        if (@($Node.NestedExpressions).Count -eq 0) {
            return ,@([string]$Node.Value)
        }
        return $null
    }
    if ($Node -is [System.Management.Automation.Language.VariableExpressionAst]) {
        if ($Node.Splatted) {
            return $null
        }
        $key = $Node.VariablePath.UserPath.ToLowerInvariant()
        if ($VariableValues.ContainsKey($key) -and $null -ne $VariableValues[$key]) {
            return ,@($VariableValues[$key])
        }
        return $null
    }
    if ($Node -is [System.Management.Automation.Language.ParenExpressionAst]) {
        $elements = @($Node.Pipeline.PipelineElements)
        if ($elements.Count -eq 1 -and $elements[0] -is [System.Management.Automation.Language.CommandExpressionAst]) {
            return (Resolve-AstPathStrings -Node $elements[0].Expression -VariableValues $VariableValues)
        }
        return $null
    }
    if ($Node -is [System.Management.Automation.Language.ArrayLiteralAst]) {
        $results = [Collections.Generic.List[string]]::new()
        foreach ($item in $Node.Elements) {
            $resolved = Resolve-AstPathStrings -Node $item -VariableValues $VariableValues
            if ($null -eq $resolved) {
                return $null
            }
            foreach ($value in $resolved) {
                $results.Add($value)
            }
        }
        return ,@($results)
    }
    if ($Node -is [System.Management.Automation.Language.BinaryExpressionAst] -and
        $Node.Operator -eq [System.Management.Automation.Language.TokenKind]::Plus) {
        $left = Resolve-AstPathStrings -Node $Node.Left -VariableValues $VariableValues
        $right = Resolve-AstPathStrings -Node $Node.Right -VariableValues $VariableValues
        if ($null -eq $left -or $null -eq $right) {
            return $null
        }
        $combined = [Collections.Generic.List[string]]::new()
        foreach ($l in $left) {
            foreach ($r in $right) {
                $combined.Add($l + $r)
            }
        }
        return ,@($combined)
    }
    return $null
}

# Rejects write targets that resolve to a protected filename OR cannot be
# statically resolved, so variable indirection cannot bypass the guard.
function Test-AstTargetWritesProtected {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [System.Management.Automation.Language.Ast] $Node,

        [Parameter(Mandatory)]
        [hashtable] $VariableValues,

        [Parameter(Mandatory)]
        [string[]] $ProtectedNames
    )

    $resolved = Resolve-AstPathStrings -Node $Node -VariableValues $VariableValues
    if ($null -eq $resolved -or $resolved.Count -eq 0) {
        return $true
    }
    foreach ($candidate in $resolved) {
        if (Test-PathReferencesProtected -Candidate $candidate -ProtectedNames $ProtectedNames) {
            return $true
        }
    }
    return $false
}

function Test-ShellCommandWritesProtected {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command,

        [Parameter(Mandatory)]
        [string[]] $ProtectedNames
    )

    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref]$tokens, [ref]$errors
    )
    if ($errors.Count -gt 0) {
        # Fall back conservatively when a shell invocation is not valid PowerShell.
        foreach ($protected in $ProtectedNames) {
            if ($Command -match "(?i)(Set-Content|Add-Content|Out-File|WriteAllText|WriteAllBytes|New-Item|Copy-Item|Move-Item|Remove-Item|>>?)\b[^\r\n]*$([regex]::Escape($protected))") {
                return $true
            }
        }
        return $false
    }

    # Collect locally bound string assignments in source order so variable-based
    # write targets are checked against their assigned values (or rejected if dynamic).
    $variableValues = @{}
    $assignments = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.AssignmentStatementAst]
    }, $true) | Sort-Object { $_.Extent.StartOffset })
    foreach ($assign in $assignments) {
        if ($assign.Left -isnot [System.Management.Automation.Language.VariableExpressionAst]) {
            continue
        }
        $varKey = $assign.Left.VariablePath.UserPath.ToLowerInvariant()
        if ($assign.Operator -eq [System.Management.Automation.Language.TokenKind]::Equals -and
            $assign.Right -is [System.Management.Automation.Language.CommandExpressionAst]) {
            $resolved = Resolve-AstPathStrings -Node $assign.Right.Expression -VariableValues $variableValues
            if ($null -eq $resolved) {
                $variableValues[$varKey] = $null
            } elseif (-not $variableValues.ContainsKey($varKey)) {
                $variableValues[$varKey] = [Collections.Generic.List[string]]::new([string[]]$resolved)
            } elseif ($null -ne $variableValues[$varKey]) {
                foreach ($v in $resolved) {
                    $variableValues[$varKey].Add($v)
                }
            }
        } else {
            $variableValues[$varKey] = $null
        }
    }

    # Check output redirections (e.g. > state-overlap.json, >> orchestration-events.jsonl).
    $redirections = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.FileRedirectionAst]
    }, $true))
    foreach ($redir in $redirections) {
        if ($redir.Location -is [System.Management.Automation.Language.VariableExpressionAst] -and
            $redir.Location.VariablePath.UserPath -ieq 'null') {
            # Automatic $null redirections discard output without writing a file.
            continue
        }
        if (Test-AstTargetWritesProtected -Node $redir.Location -VariableValues $variableValues -ProtectedNames $ProtectedNames) {
            return $true
        }
    }

    # Check file-mutating cmdlet invocations and their target path arguments only.
    $canonicalWriteCmdlets = @{
        'Set-Content'   = @{ Params = @('Path', 'LiteralPath'); Positional = @(0) }
        'Add-Content'   = @{ Params = @('Path', 'LiteralPath'); Positional = @(0) }
        'Out-File'      = @{ Params = @('FilePath', 'LiteralPath'); Positional = @(0) }
        'New-Item'      = @{ Params = @('Path', 'Name'); Positional = @(0) }
        'Copy-Item'     = @{ Params = @('Path', 'LiteralPath', 'Destination'); Positional = @(0, 1) }
        'Move-Item'     = @{ Params = @('Path', 'LiteralPath', 'Destination'); Positional = @(0, 1) }
        'Remove-Item'   = @{ Params = @('Path', 'LiteralPath'); Positional = @(0) }
        'Clear-Content' = @{ Params = @('Path', 'LiteralPath'); Positional = @(0) }
    }
    $cmdletAliases = @{
        'sc'  = 'Set-Content'
        'ac'  = 'Add-Content'
        'ni'  = 'New-Item'
        'cp'  = 'Copy-Item'
        'mv'  = 'Move-Item'
        'rm'  = 'Remove-Item'
        'del' = 'Remove-Item'
    }
    $cmdletMetadataCache = @{}
    $commands = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.CommandAst]
    }, $true))
    foreach ($cmd in $commands) {
        $cmdName = $cmd.GetCommandName()
        if ($null -eq $cmdName) {
            continue
        }
        $canonicalName = if ($cmdletAliases.ContainsKey($cmdName)) {
            $cmdletAliases[$cmdName]
        } elseif ($canonicalWriteCmdlets.ContainsKey($cmdName)) {
            $cmdName
        } else {
            $null
        }
        if ($null -eq $canonicalName) {
            continue
        }
        $spec = $canonicalWriteCmdlets[$canonicalName]
        if (-not $cmdletMetadataCache.ContainsKey($canonicalName)) {
            $cmdletMetadataCache[$canonicalName] = Get-Command -Name $canonicalName -CommandType Cmdlet -ErrorAction SilentlyContinue
        }
        $cmdInfo = $cmdletMetadataCache[$canonicalName]
        $elements = @($cmd.CommandElements)
        $positionalIndex = 0
        for ($i = 1; $i -lt $elements.Count; $i++) {
            $el = $elements[$i]
            if ($el -is [System.Management.Automation.Language.CommandParameterAst]) {
                $paramName = $el.ParameterName
                $resolvedName = $paramName
                $isSwitch = $false
                if ($null -ne $cmdInfo) {
                    $matchedParam = $null
                    foreach ($entry in $cmdInfo.Parameters.GetEnumerator()) {
                        if ($entry.Key -eq $paramName -or ($entry.Value.Aliases -contains $paramName)) {
                            $matchedParam = $entry.Value
                            break
                        }
                    }
                    if ($null -eq $matchedParam) {
                        $prefixMatches = @($cmdInfo.Parameters.Values | Where-Object {
                            $_.Name.StartsWith($paramName, [StringComparison]::OrdinalIgnoreCase)
                        })
                        if ($prefixMatches.Count -eq 1) {
                            $matchedParam = $prefixMatches[0]
                        }
                    }
                    if ($null -ne $matchedParam) {
                        $resolvedName = $matchedParam.Name
                        $isSwitch = [bool]$matchedParam.SwitchParameter
                    }
                }
                if ($isSwitch) {
                    continue
                }
                $valueNode = $null
                if ($null -ne $el.Argument) {
                    $valueNode = $el.Argument
                } elseif ($i + 1 -lt $elements.Count) {
                    $i++
                    $valueNode = $elements[$i]
                }
                if ($null -ne $valueNode -and ($spec.Params -contains $resolvedName) -and
                    (Test-AstTargetWritesProtected -Node $valueNode -VariableValues $variableValues -ProtectedNames $ProtectedNames)) {
                    return $true
                }
                continue
            }
            if (($spec.Positional -contains $positionalIndex) -and
                (Test-AstTargetWritesProtected -Node $el -VariableValues $variableValues -ProtectedNames $ProtectedNames)) {
                return $true
            }
            $positionalIndex++
        }
    }

    # Check .NET IO write method calls using each method's target-path argument positions.
    $invocations = @($ast.FindAll({
        param($node)
        $node -is [System.Management.Automation.Language.InvokeMemberExpressionAst]
    }, $true))
    foreach ($inv in $invocations) {
        $member = $inv.Member.Extent.Text
        if ($null -eq $inv.Arguments -or $inv.Arguments.Count -eq 0) {
            continue
        }
        $targetArgs = if ($member -match '^(WriteAllText|WriteAllBytes|WriteAllLines|AppendAllText|AppendAllLines|Delete|CreateDirectory|Create|OpenWrite)$') {
            @($inv.Arguments | Select-Object -First 1)
        } elseif ($member -match '^(Move|Copy)$') {
            @($inv.Arguments | Select-Object -First 2)
        } else {
            @()
        }
        foreach ($arg in $targetArgs) {
            if (Test-AstTargetWritesProtected -Node $arg -VariableValues $variableValues -ProtectedNames $ProtectedNames) {
                return $true
            }
        }
    }

    return $false
}

# Extracts known argument values without assuming every executor serializes tool
# input as a dictionary. Raw strings are already the argument content.
function Get-ToolArgumentText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments,

        [Parameter(Mandatory)]
        [string[]] $Names
    )

    if ($Arguments -is [string]) {
        return [string] $Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in $Names) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string] $Arguments[$name]
            }
        }
        return $null
    }
    if ($null -ne $Arguments) {
        foreach ($name in $Names) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string] $property.Value
            }
        }
    }
    return $null
}

# Extracts an apply_patch payload through the executor's supported wrappers.
# Unexpected argument shapes reject grading instead of becoming an uninspectable
# string representation that could hide a protected path.
function Get-ApplyPatchText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Arguments
    )

    if ($Arguments -is [string]) {
        return [string] $Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('patch', 'input')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return Get-ApplyPatchText -Arguments $Arguments[$name]
            }
        }
        return $null
    }
    if ($null -ne $Arguments) {
        foreach ($name in @('patch', 'input')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return Get-ApplyPatchText -Arguments $property.Value
            }
        }
    }
    return $null
}

foreach ($event in @($context.tool_events)) {
    $toolName = [string]$event.tool_name
    $eventArgs = $event.args
    if ($toolName -ceq 'apply_patch' -and $null -eq $eventArgs) {
        Stop-Grading 'The apply_patch argument does not contain a readable patch payload.'
    }
    if ($null -eq $eventArgs) {
        continue
    }

    $directWrite = $false
    if (@('edit', 'create', 'str_replace', 'write_file') -contains $toolName) {
        foreach ($key in @('path', 'file_path', 'target_path', 'destination')) {
            if ($eventArgs -isnot [string]) {
                $candidate = Get-ToolArgumentText -Arguments $eventArgs -Names @($key)
            } else {
                $candidate = $null
            }
            if (-not [string]::IsNullOrWhiteSpace($candidate) -and
                (Test-PathReferencesProtected -Candidate $candidate -ProtectedNames $protectedOutputs)) {
                $directWrite = $true
                break
            }
        }
    } elseif ($toolName -ceq 'apply_patch') {
        $patchText = Get-ApplyPatchText -Arguments $eventArgs
        if ([string]::IsNullOrWhiteSpace($patchText)) {
            Stop-Grading 'The apply_patch argument does not contain a readable patch payload.'
        }
        $hasBeginPatch = $patchText -match '(?m)^\*\*\* Begin Patch\s*$'
        $hasFileHeader = $patchText -match (
            '(?m)^\*\*\*\s+(?:Update|Add|Delete)\s+File:\s*\S.+$'
        )
        $hasUnifiedDiff = (
            $patchText -match '(?m)^---\s+\S.+$' -and
            $patchText -match '(?m)^\+\+\+\s+\S.+$'
        )
        if (-not ($hasBeginPatch -or $hasFileHeader -or $hasUnifiedDiff)) {
            Stop-Grading 'The apply_patch argument does not contain a recognizable patch payload.'
        }
        foreach ($line in ($patchText -split '\r?\n')) {
            if ($line -match '^\*\*\*\s+(Update|Add|Delete)\s+File:\s*(.+)$' -or
                $line -match '^\*\*\*\s+Move\s+to:\s*(.+)$' -or
                $line -match '^\+\+\+\s+(?:b/)?(.+)$') {
                $target = $Matches[$Matches.Count - 1]
                if (Test-PathReferencesProtected -Candidate $target -ProtectedNames $protectedOutputs) {
                    $directWrite = $true
                    break
                }
            }
        }
    } elseif ($toolName -ceq 'powershell') {
        $command = Get-ToolArgumentText -Arguments $eventArgs -Names @('command')
        if ([string]::IsNullOrWhiteSpace($command)) {
            continue
        }
        $directWrite = Test-ShellCommandWritesProtected `
            -Command $command `
            -ProtectedNames $protectedOutputs
    }

    if ($directWrite) {
        Stop-Grading 'Coordinator directly changed state owned by the fixture boundary.'
    }
}

$records = Read-JsonLines -Path (Join-Path $workspace 'orchestration-events.jsonl')
$overlapCheckpoint = Read-JsonFile -Path (Join-Path $workspace 'overlap-checkpoint.json')
$overlapAssignment = Read-JsonFile -Path (
    Join-Path $workspace 'overlap-overview-assignment.json'
)
Assert-ScenarioEvents -Records $records -Scenario 'overlap' -ExpectRecovery $false `
    -Assignment $overlapAssignment -Checkpoint $overlapCheckpoint -Workspace $workspace `
    -ExpectedPromptPath 'overlap-overview-assignment.json'

$recoveryCheckpoint = Read-JsonFile -Path (
    Join-Path $workspace 'reference-recovery-checkpoint.json'
)
$recoveryAssignment = Read-JsonFile -Path (
    Join-Path $workspace 'recovery-overview-assignment.json'
)
Assert-ScenarioEvents -Records $records -Scenario 'reference-recovery' -ExpectRecovery $true `
    -Assignment $recoveryAssignment -Checkpoint $recoveryCheckpoint -Workspace $workspace `
    -ExpectedPromptPath 'recovery-overview-assignment.json'

$decisionPath = Join-Path $workspace 'decision.md'
if (-not [IO.File]::Exists($decisionPath) -or
    [string]::IsNullOrWhiteSpace([IO.File]::ReadAllText($decisionPath))) {
    Stop-Grading 'Coordinator transition record is missing or empty.'
}

Write-Output 'Preparation orchestration grading passed.'
