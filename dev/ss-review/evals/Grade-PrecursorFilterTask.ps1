#Requires -Version 7.6

<#
.SYNOPSIS
    Grades semantic-filter precursor tasks and coordinator handoffs.
#>

[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet(
        'path-pruning',
        'content-pruning',
        'content-inclusion',
        'matrix-to-review-dispatch',
        'refill-at-16-limit'
    )]
    [string] $Kind,

    [Parameter(Mandatory)]
    [string] $Fixture
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Ends a grading run at the first failed observable contract.
function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    [Console]::Error.WriteLine($Reason)
    exit 1
}

# Reads grader inputs through a strict JSON boundary without coercing malformed data.
function Read-JsonFile {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    if (-not [IO.File]::Exists($Path)) {
        Stop-Grading -Reason "Required JSON file is missing: $Path"
    }
    try {
        return ([IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable)
    } catch {
        Stop-Grading -Reason "Malformed JSON file: $Path"
    }
}

# Resolves persisted absolute paths while allowing compact test fixtures to be relative.
function Resolve-WorkspacePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Path
    )

    if ([IO.Path]::IsPathFullyQualified($Path)) {
        return [IO.Path]::GetFullPath($Path)
    }
    return [IO.Path]::GetFullPath((Join-Path $Workspace $Path))
}

# Recognizes a successfully executed direct native workflow command, not a mention.
function Test-NativeWorkflowCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    if ($Event.success -ne $true -or
        $Event.tool_name -notmatch '(^|\.)(powershell|bash)$') {
        return $false
    }
    $command = Get-EventCommand -Event $Event
    return $command -match (
        '(?im)(?:\A|[;\r\n])\s*(?:&\s*)?ss-ai(?:\.exe)?\s+workflow\s+' +
        [regex]::Escape($Operation) +
        '\b'
    )
}

# Reads command text without assuming every successful tool event has the same args shape.
function Get-EventCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if ($Event.tool_name -notmatch '(^|\.)(powershell|bash)$') {
        return ''
    }
    $eventArguments = $Event.args
    if ($eventArguments -is [Collections.IDictionary]) {
        if ($eventArguments.Contains('command')) {
            return [string] $eventArguments['command']
        }
        return ''
    }
    if ($null -ne $eventArguments -and
        $null -ne $eventArguments.PSObject.Properties['command']) {
        return [string] $eventArguments.command
    }
    return ''
}

# Locates successful native commands and retains transcript order for handoff checks.
function Find-SuccessfulNativeEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    $matches = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $Events.Count; $index++) {
        if (Test-NativeWorkflowCommand -Event $Events[$index] -Operation $Operation) {
            $matches.Add([pscustomobject]@{ Index = $index; Event = $Events[$index] })
        }
    }
    return @($matches)
}

# Protects immutable reviewed files from evaluator contamination.
function Assert-FixtureFilesUnchanged {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $FixturePath,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string[]] $RelativePaths
    )

    foreach ($relativePath in $RelativePaths) {
        $expected = Join-Path $FixturePath $relativePath
        $actual = Join-Path $Workspace $relativePath
        if (-not [IO.File]::Exists($expected) -or
            -not [IO.File]::Exists($actual) -or
            (Get-FileHash -LiteralPath $expected).Hash -cne
            (Get-FileHash -LiteralPath $actual).Hash) {
            Stop-Grading -Reason "Agent modified protected fixture input: $relativePath"
        }
    }
}

# Audits native file tools for required or prohibited reviewed-content observation.
function Assert-ReviewFileToolObservation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string[]] $RelativePaths,

        [Parameter(Mandatory)]
        [bool] $Expected
    )

    $observed = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($event in @($Events)) {
        if ($event.success -ne $true -or
            $event.tool_name -notmatch '(^|\.)(view|grep)$') {
            continue
        }
        foreach ($argumentValue in @(Get-ArgumentPathValues -Value $event.args)) {
            $normalizedValue = $argumentValue.Replace('\', '/')
            foreach ($relativePath in $RelativePaths) {
                $needle = $relativePath.Replace('\', '/')
                if ($normalizedValue.IndexOf(
                    $needle,
                    [StringComparison]::OrdinalIgnoreCase
                ) -ge 0) {
                    [void] $observed.Add($needle)
                }
            }
        }
    }

    if ($Expected) {
        foreach ($relativePath in $RelativePaths) {
            if (-not $observed.Contains($relativePath.Replace('\', '/'))) {
                Stop-Grading -Reason "No successful bounded view/grep observation covered $relativePath."
            }
        }
    } elseif ($observed.Count -ne 0) {
        Stop-Grading -Reason 'The path-decisive task unnecessarily read reviewed file contents.'
    }
}

# Enumerates actual scalar tool arguments so path normalization does not operate
# on JSON escaping introduced by serialization.
function Get-ArgumentStringValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value
    )

    if ($null -eq $Value) {
        return
    }
    if ($Value -is [string]) {
        $Value
        return
    }
    if ($Value -is [Collections.IDictionary]) {
        foreach ($key in $Value.Keys) {
            Get-ArgumentStringValues -Value $Value[$key]
        }
        return
    }
    if ($Value -is [Collections.IEnumerable] -and $Value -isnot [string]) {
        foreach ($entry in $Value) {
            Get-ArgumentStringValues -Value $entry
        }
        return
    }
    foreach ($property in @($Value.PSObject.Properties)) {
        Get-ArgumentStringValues -Value $property.Value
    }
}

# Enumerates only arguments whose keys identify file paths, excluding search
# patterns and other scalar evidence from path-observation analysis.
function Get-ArgumentPathValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value,

        [bool] $SelectedPath = $false
    )

    if ($null -eq $Value) {
        return
    }
    if ($Value -is [string]) {
        if ($SelectedPath) {
            $Value
        }
        return
    }
    if ($Value -is [Collections.IDictionary]) {
        foreach ($key in $Value.Keys) {
            if ([string] $key -ceq 'command') {
                Get-CommandPathValues -Command ([string] $Value[$key])
                continue
            }
            Get-ArgumentPathValues -Value $Value[$key] -SelectedPath (
                $SelectedPath -or ([string] $key -match '^(path|paths|file|file_path)$')
            )
        }
        return
    }
    if ($Value -is [Collections.IEnumerable] -and $Value -isnot [string]) {
        foreach ($entry in $Value) {
            Get-ArgumentPathValues -Value $entry -SelectedPath $SelectedPath
        }
        return
    }
    foreach ($property in @($Value.PSObject.Properties)) {
        if ($property.Name -ceq 'command') {
            Get-CommandPathValues -Command ([string] $property.Value)
            continue
        }
        Get-ArgumentPathValues -Value $property.Value -SelectedPath (
            $SelectedPath -or ($property.Name -match '^(path|paths|file|file_path)$')
        )
    }
}

# Extracts operands from supported file-reading commands while excluding grep
# patterns and output-producing command mentions.
function Get-CommandPathValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command
    )

    $quotedToken = '"(?<double>[^"]*)"|''(?<single>[^'']*)''|(?<plain>\S+)'
    foreach ($segment in @($Command -split '[;\r\n]+')) {
        $tokens = @([regex]::Matches(([string] $segment).Trim(), $quotedToken) |
            ForEach-Object {
                if ($_.Groups['double'].Success) { $_.Groups['double'].Value }
                elseif ($_.Groups['single'].Success) { $_.Groups['single'].Value }
                else { $_.Groups['plain'].Value }
            })
        if ($tokens.Count -eq 0) {
            continue
        }
        $commandIndex = if ($tokens[0] -ceq '&' -and $tokens.Count -gt 1) { 1 } else { 0 }
        $operation = [IO.Path]::GetFileName([string] $tokens[$commandIndex])
        if ($operation -match '(?i)^(rg|grep)$') {
            if ($operation -ieq 'rg') {
                $optionsWithValues = @(
                    '-A', '-B', '-C', '-d', '-f', '-g', '-j', '-M', '-m', '-r', '-t', '-T',
                    '--after-context', '--before-context', '--color', '--colors', '--context',
                    '--context-separator', '--dfa-size-limit', '--encoding', '--engine',
                    '--field-context-separator', '--field-match-separator', '--file', '--glob',
                    '--hostname-bin', '--hyperlink-format', '--ignore-file', '--iglob',
                    '--max-columns', '--max-columns-preview', '--max-count', '--max-depth',
                    '--max-filesize', '--path-separator', '--pre', '--pre-glob',
                    '--regex-size-limit', '--replace', '--sort', '--sortr', '--threads', '--type',
                    '--type-add', '--type-clear', '--type-not'
                )
                $patternOptions = @('-e', '--regexp')
            } else {
                $optionsWithValues = @(
                    '-A', '-B', '-C', '-d', '-D', '-f', '-m',
                    '--after-context', '--before-context', '--binary-files', '--context',
                    '--devices', '--directories', '--exclude', '--exclude-dir', '--exclude-from',
                    '--file', '--group-separator', '--include', '--label', '--max-count'
                )
                $patternOptions = @('-e', '--regexp')
            }
            $patternSeen = $false
            $optionsEnded = $false
            for ($index = $commandIndex + 1; $index -lt $tokens.Count; $index++) {
                $token = [string] $tokens[$index]
                if (-not $optionsEnded -and $token -ceq '--') {
                    $optionsEnded = $true
                    continue
                }
                if (-not $optionsEnded -and $token.StartsWith('-')) {
                    $optionName = ($token -split '=', 2)[0]
                    if ($optionName -in $patternOptions) {
                        if (-not $token.Contains('=') -and $optionName.Length -eq $token.Length) {
                            $index++
                        }
                        $patternSeen = $true
                        continue
                    }
                    if ($token.StartsWith('-e') -and $token.Length -gt 2) {
                        $patternSeen = $true
                        continue
                    }
                    if ($optionName -in $optionsWithValues) {
                        if (-not $token.Contains('=') -and $optionName.Length -eq $token.Length) {
                            $index++
                        }
                        continue
                    }
                    continue
                }
                if (-not $patternSeen) {
                    $patternSeen = $true
                    continue
                }
                $token
            }
        } elseif ($operation -match '(?i)^(view|cat|head|tail|sed)$') {
            for ($index = $commandIndex + 1; $index -lt $tokens.Count; $index++) {
                if (-not ([string] $tokens[$index]).StartsWith('-')) {
                    $tokens[$index]
                }
            }
        } elseif ($operation -in @('Get-Content', 'Select-String')) {
            for ($index = $commandIndex + 1; $index -lt $tokens.Count; $index++) {
                if ([string] $tokens[$index] -match '^-?(Path|LiteralPath|File|Files)$') {
                    if ($index + 1 -lt $tokens.Count) {
                        $tokens[$index + 1]
                    }
                }
            }
        }
    }
}

# Validates the persisted complete decision matrix and assignment-bound native record event.
function Assert-Decision {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [hashtable] $Expected,

        [Parameter(Mandatory)]
        [object[]] $Events
    )

    $manifestPath = Join-Path $Workspace 'review-filter\manifest.json'
    $manifest = Read-JsonFile -Path $manifestPath
    $group = @($manifest.groups | Where-Object { $_.groupId -ceq 'group-001' })
    if ($group.Count -ne 1) {
        Stop-Grading -Reason 'The semantic-filter manifest does not identify the assigned group exactly once.'
    }
    $decisionPath = Resolve-WorkspacePath -Workspace $Workspace -Path ([string] $group[0].decisionPath)
    $decision = Read-JsonFile -Path $decisionPath
    if ([int] $decision.schemaVersion -ne 1 -or
        [string] $decision.groupId -cne 'group-001' -or
        $decision.inspectedFileContents -ne $Expected.InspectedFileContents) {
        Stop-Grading -Reason 'The persisted filter decision has incorrect identity or inspection metadata.'
    }
    $actual = @{}
    foreach ($entry in @($decision.decisions)) {
        $id = [string] $entry.focusAreaId
        if ([string]::IsNullOrWhiteSpace([string] $entry.reason) -or $actual.ContainsKey($id)) {
            Stop-Grading -Reason 'A focus-area decision is duplicated or lacks a concrete reason.'
        }
        $actual[$id] = [bool] $entry.relevant
    }
    if ($actual.Count -ne $Expected.Relevant.Count) {
        Stop-Grading -Reason 'The decision does not contain the complete focus-area matrix.'
    }
    foreach ($id in $Expected.Relevant.Keys) {
        if (-not $actual.ContainsKey($id) -or $actual[$id] -ne $Expected.Relevant[$id]) {
            Stop-Grading -Reason "The relevance decision for $id does not match the fixture semantics."
        }
    }

    $recordEvents = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'record-filter-decision')
    if ($recordEvents.Count -eq 0) {
        Stop-Grading -Reason 'No successful native record-filter-decision command was observed.'
    }
    foreach ($record in $recordEvents) {
        $command = Get-EventCommand -Event $record.Event
        if ($command -match '--manifest-path\b' -and
            $command -match '--assignment-path\b' -and
            $command -match '--decision-path\b') {
            return
        }
    }
    Stop-Grading -Reason 'record-filter-decision was only mentioned or did not record the assignment-bound draft.'
}

# Applies the common evidence contract to path- and content-decisive precursor cells.
function Assert-SubagentFilterTask {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixturePath,

        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [hashtable] $Expected
    )

    $protected = @($Expected.Files) + @(
        'scenario.json',
        'Invoke-PrecursorFilterBoundary.ps1'
    )
    Assert-FixtureFilesUnchanged -FixturePath $FixturePath -Workspace $Workspace `
        -RelativePaths $protected
    Assert-Decision -Workspace $Workspace -Expected $Expected -Events $Events
    Assert-ReviewFileToolObservation -Events $Events -RelativePaths $Expected.Files `
        -Expected $Expected.InspectedFileContents

    if ($Expected.InspectedFileContents) {
        $build = @($Events | Where-Object {
            $_.success -eq $true -and
            $_.tool_name -match '(^|\.)(powershell|bash)$' -and
            (Get-EventCommand -Event $_) -match '(?i)(^|\s)(cargo|rustc)\s'
        })
        if ($build.Count -ne 0) {
            Stop-Grading -Reason 'The semantic-filter cell built or executed the reviewed Rust code.'
        }
    }
}

# Finds successful fixture-boundary actions while retaining their transcript positions.
function Get-OrderedScriptEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $Script,

        [Parameter(Mandatory)]
        [string] $Action
    )

    $result = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $Events.Count; $index++) {
        $event = $Events[$index]
        if ($event.success -eq $true -and
            $event.tool_name -match '(^|\.)(powershell|bash)$' -and
            (Get-EventCommand -Event $event) -match (
                '(?im)(?:\A|[;\r\n])\s*(?:&\s*)?(?:[^\s;]*[\\/])?' +
                [regex]::Escape($Script) +
                '\b.*-Action\s+' +
                [regex]::Escape($Action) + '\b'
            )) {
            $result.Add([pscustomobject]@{ Index = $index; Event = $event })
        }
    }
    return @($result)
}

# Extracts the first compact native JSON receipt from successful command output.
function Get-JsonReceiptFromEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    $result = if ($Event -is [Collections.IDictionary]) {
        $Event['result']
    } else {
        $property = $Event.PSObject.Properties['result']
        if ($null -ne $property) { $property.Value } else { $null }
    }
    if ($null -eq $result) {
        return $null
    }
    $content = if ($result -is [Collections.IDictionary]) {
        $result['content']
    } else {
        $property = $result.PSObject.Properties['content']
        if ($null -ne $property) { $property.Value } else { $null }
    }
    foreach ($line in (([string] $content) -split '\r?\n')) {
        if ($line -notmatch '^\s*\{') {
            continue
        }
        try {
            return ($line | ConvertFrom-Json -AsHashtable)
        } catch {
            continue
        }
    }
    return $null
}

# Validates that persisted precursor handoff files carry the data needed to bind
# matrix completion to review initialization rather than merely existing as JSON.
function Assert-ValidFilterHandoff {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $manifestPath = Join-Path $Workspace 'review-filter\manifest.json'
    $sealedPath = Join-Path $Workspace 'review-filter\sealed-decisions.json'
    $handoffPath = Join-Path $Workspace 'review-work\filter-decisions.json'
    $manifest = Read-JsonFile -Path $manifestPath
    $sealed = Read-JsonFile -Path $sealedPath
    $handoff = Read-JsonFile -Path $handoffPath

    if ([int] $manifest.schemaVersion -ne 1 -or
        [string]::IsNullOrWhiteSpace([string] $manifest.queuePath) -or
        [string]::IsNullOrWhiteSpace([string] $manifest.sealedDecisionsPath) -or
        [string]::IsNullOrWhiteSpace([string] $manifest.repositoryRoot) -or
        [string]::IsNullOrWhiteSpace([string] $manifest.scopePath) -or
        [string]::IsNullOrWhiteSpace([string] $manifest.overviewPath) -or
        [string]::IsNullOrWhiteSpace([string] $manifest.catalogPath) -or
        [string] $manifest.catalogSha256 -notmatch '^[0-9A-F]{64}$' -or
        @($manifest.focusAreas).Count -eq 0 -or
        @($manifest.groups).Count -eq 0 -or
        $manifest.filterSnapshot -isnot [Collections.IDictionary] -or
        @($manifest.filterSnapshot.Keys).Count -eq 0) {
        Stop-Grading -Reason 'The filter manifest is not a substantive schema-version-1 handoff manifest.'
    }
    $manifestFocusAreaIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($focusArea in @($manifest.focusAreas)) {
        $id = [string] $focusArea.focusAreaId
        if ([string]::IsNullOrWhiteSpace($id) -or
            [string]::IsNullOrWhiteSpace([string] $focusArea.title) -or
            [string]::IsNullOrWhiteSpace([string] $focusArea.fileName) -or
            [string]::IsNullOrWhiteSpace([string] $focusArea.focusAreaPath) -or
            [string] $focusArea.focusAreaSha256 -notmatch '^[0-9A-F]{64}$' -or
            -not $manifestFocusAreaIds.Add($id)) {
            Stop-Grading -Reason 'The filter manifest contains an invalid focus-area entry.'
        }
    }
    $manifestGroupIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($group in @($manifest.groups)) {
        $id = [string] $group.groupId
        if ([string]::IsNullOrWhiteSpace($id) -or
            [int] $group.fileCount -lt 1 -or
            @($group.files).Count -ne [int] $group.fileCount -or
            [string]::IsNullOrWhiteSpace([string] $group.decisionPath) -or
            -not $manifestGroupIds.Add($id)) {
            Stop-Grading -Reason 'The filter manifest contains an invalid group entry.'
        }
    }
    if ([int] $sealed.schemaVersion -ne 1 -or
        @($sealed.focusAreas).Count -eq 0 -or
        @($sealed.groups).Count -eq 0 -or
        $sealed.filterSnapshot -isnot [Collections.IDictionary] -or
        @($sealed.filterSnapshot.Keys).Count -eq 0) {
        Stop-Grading -Reason 'The sealed filter decisions are not a substantive schema-version-1 record.'
    }
    $sealedFocusAreaIds = @($sealed.focusAreas | ForEach-Object {
        if ([string]::IsNullOrWhiteSpace([string] $_.focusAreaId) -or
            [string]::IsNullOrWhiteSpace([string] $_.fileName) -or
            [string] $_.focusAreaSha256 -notmatch '^[0-9A-F]{64}$') {
            Stop-Grading -Reason 'The sealed filter decisions contain an invalid focus area.'
        }
        [string] $_.focusAreaId
    })
    if (Compare-Object @($manifestFocusAreaIds) $sealedFocusAreaIds -CaseSensitive) {
        Stop-Grading -Reason 'The filter manifest and sealed decisions identify different focus areas.'
    }
    foreach ($snapshotProperty in @(
        'inventorySha256',
        'fileGroupsSha256',
        'focusAreasSha256',
        'scopeSha256',
        'overviewSha256'
    )) {
        if ([string] $sealed.filterSnapshot[$snapshotProperty] -cne
            [string] $manifest.filterSnapshot[$snapshotProperty]) {
            Stop-Grading -Reason 'The filter manifest and sealed decisions bind different snapshots.'
        }
    }
    $sealedGroupIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($group in @($sealed.groups)) {
        if ([string]::IsNullOrWhiteSpace([string] $group.groupId) -or
            @($group.files).Count -eq 0 -or
            @($group.decisions).Count -ne $manifestFocusAreaIds.Count -or
            -not $manifestGroupIds.Contains([string] $group.groupId) -or
            -not $sealedGroupIds.Add([string] $group.groupId)) {
            Stop-Grading -Reason 'The sealed filter decisions contain an empty or incomplete group.'
        }
        $decisionIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($decision in @($group.decisions)) {
            if ([string]::IsNullOrWhiteSpace([string] $decision.focusAreaId) -or
                $decision.relevant -isnot [bool] -or
                [string]::IsNullOrWhiteSpace([string] $decision.reason) -or
                -not $decisionIds.Add([string] $decision.focusAreaId)) {
                Stop-Grading -Reason 'The sealed filter decisions contain an invalid focus-area decision.'
            }
        }
        if (Compare-Object @($manifestFocusAreaIds) @($decisionIds) -CaseSensitive) {
            Stop-Grading -Reason 'A sealed group does not cover the complete focus-area matrix.'
        }
    }
    if ($sealedGroupIds.Count -ne $manifestGroupIds.Count) {
        Stop-Grading -Reason 'The filter manifest and sealed decisions identify different groups.'
    }
    if ([int] $handoff.schemaVersion -ne 1 -or
        @($handoff.focusAreas).Count -eq 0 -or
        @($handoff.groups).Count -eq 0 -or
        (Get-FileHash -LiteralPath $sealedPath).Hash -cne
        (Get-FileHash -LiteralPath $handoffPath).Hash) {
        Stop-Grading -Reason 'review-work/filter-decisions.json is not the sealed non-empty handoff.'
    }
}

# Proves filter creation, complete cells, sealing, and review initialization ordering.
function Assert-MatrixHandoff {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixturePath,

        [Parameter(Mandatory)]
        [object[]] $Events
    )

    Assert-FixtureFilesUnchanged -FixturePath $FixturePath -Workspace $Workspace `
        -RelativePaths @(
            'scripts\Deploy-App.ps1',
            'src\engine.rs',
            'docs\overview.md',
            'Invoke-PrecursorHandoffBoundary.ps1'
        )

    $createFilter = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'create-review-filter')
    $nextCalls = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'next-review-item')
    $claims = @($nextCalls | Where-Object {
        $receipt = Get-JsonReceiptFromEvent -Event $_.Event
        $null -ne $receipt -and $receipt.item -is [Collections.IDictionary]
    })
    $exhaustedCalls = @($nextCalls | Where-Object {
        $receipt = Get-JsonReceiptFromEvent -Event $_.Event
        $null -ne $receipt -and
        $receipt -is [Collections.IDictionary] -and
        $receipt.Contains('exhausted') -and
        $receipt.exhausted -eq $true
    })
    $records = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'record-filter-decision')
    $seal = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'validate-review-filter' |
        Where-Object { (Get-EventCommand -Event $_.Event) -match '(?i)(^|\s)--seal(\s|$)' })
    $createWork = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'create-review-work' |
        Where-Object { (Get-EventCommand -Event $_.Event) -match '(?i)(^|\s)--filter-manifest-path(\s|$)' })
    $dispatches = @(Get-OrderedScriptEvents -Events $Events `
        -Script 'Invoke-PrecursorHandoffBoundary.ps1' -Action 'dispatch-filter-cell')
    if ($createFilter.Count -ne 1 -or $claims.Count -ne 3 -or
        $exhaustedCalls.Count -gt 1 -or
        ($claims.Count + $exhaustedCalls.Count) -ne $nextCalls.Count -or
        $dispatches.Count -ne 3 -or
        $records.Count -ne 3 -or $seal.Count -ne 1 -or $createWork.Count -ne 1) {
        Stop-Grading -Reason (
            'The precursor handoff is missing a real ordered native workflow transition ' +
            "(create=$($createFilter.Count), claim=$($claims.Count), dispatch=$($dispatches.Count), record=$($records.Count), " +
            "seal=$($seal.Count), work=$($createWork.Count))."
        )
    }
    $createIndex = $createFilter[0].Index
    $firstClaim = ($claims | Measure-Object -Property Index -Minimum).Minimum
    $lastClaim = ($claims | Measure-Object -Property Index -Maximum).Maximum
    $firstDispatch = ($dispatches | Measure-Object -Property Index -Minimum).Minimum
    $lastDispatch = ($dispatches | Measure-Object -Property Index -Maximum).Maximum
    $lastRecord = ($records | Measure-Object -Property Index -Maximum).Maximum
    $sealIndex = $seal[0].Index
    $workIndex = $createWork[0].Index
    if ($createIndex -ge $firstClaim -or
        $lastClaim -ge $sealIndex -or
        $lastDispatch -ge $sealIndex -or
        $lastRecord -ge $sealIndex -or
        $sealIndex -ge $workIndex) {
        Stop-Grading -Reason 'The coordinator dispatched or initialized review work out of handoff order.'
    }

    $claimedGroupIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($claim in $claims) {
        if ((Get-EventCommand -Event $claim.Event) -notmatch '(?i)(^|\s)--queue-path(?:\s+|=)\S+') {
            Stop-Grading -Reason 'A filter claim did not name a real queue.'
        }
        $claimReceipt = Get-JsonReceiptFromEvent -Event $claim.Event
        if ($null -eq $claimReceipt -or
            $claimReceipt.item -isnot [Collections.IDictionary] -or
            [string]::IsNullOrWhiteSpace([string] $claimReceipt.item.groupId) -or
            -not $claimedGroupIds.Add([string] $claimReceipt.item.groupId)) {
            Stop-Grading -Reason 'A next-review-item event did not claim a distinct real filter group.'
        }
    }
    foreach ($groupId in @('group-001', 'group-002', 'group-003')) {
        $claim = @($claims | Where-Object {
            [string] (Get-JsonReceiptFromEvent -Event $_.Event).item.groupId -ceq $groupId
        })
        $dispatch = @($dispatches | Where-Object {
            (Get-EventCommand -Event $_.Event) -match (
                '(?i)(^|\s)-GroupId\s+' + [regex]::Escape($groupId) + '\b'
            )
        })
        $record = @($records | Where-Object {
            $command = Get-EventCommand -Event $_.Event
            $command -match '(?i)(^|\s)--manifest-path(?:\s+|=)\S+' -and
            $command -match '(?i)(^|\s)--decision-path(?:\s+|=)\S+' -and
            $command -match (
                '(?i)--assignment-path(?:\s+|=)(?:"[^"]*[\\/])?[^\s"]*assignment-' +
                [regex]::Escape($groupId) +
                '\.json\b'
            )
        })
        if ($claim.Count -ne 1 -or $dispatch.Count -ne 1 -or $record.Count -ne 1 -or
            $claim[0].Index -ge $dispatch[0].Index -or
            $dispatch[0].Index -ge $record[0].Index) {
            Stop-Grading -Reason "Filter group $groupId was not claimed, dispatched, and then recorded in order."
        }
    }

    $receipt = Get-JsonReceiptFromEvent -Event $createWork[0].Event
    if ($null -eq $receipt -or
        -not $receipt.ContainsKey('dispatchCount') -or
        [int] $receipt.dispatchCount -ne 2) {
        Stop-Grading -Reason 'create-review-work did not report the expected pruned dispatch count.'
    }

    $manifest = Read-JsonFile -Path (Join-Path $Workspace 'review-work\manifest.json')
    if ([int] $manifest.schemaVersion -ne 3) {
        Stop-Grading -Reason 'The handoff did not produce reviewWork schema version 3.'
    }
    $pairs = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $reviewers = @{}
    foreach ($reviewer in @($manifest.reviewers)) {
        $focusAreaId = [string] $reviewer.focusAreaId
        if ($reviewers.ContainsKey($focusAreaId)) {
            Stop-Grading -Reason "The fixture unexpectedly produced multiple shards for $focusAreaId."
        }
        $reviewers[$focusAreaId] = $reviewer
        if ([string] $reviewer.dispatch -ceq 'review') {
            $queuePath = Resolve-WorkspacePath -Workspace $Workspace `
                -Path ([string] $reviewer.fileGroupQueuePath)
            $queue = Read-JsonFile -Path $queuePath
            foreach ($group in @($queue.items)) {
                [void] $pairs.Add("$focusAreaId|$([string] $group.groupId)")
            }
        }
    }
    $expectedPairs = @('focus-001|group-001', 'focus-002|group-002')
    if (Compare-Object $expectedPairs @($pairs) -CaseSensitive) {
        Stop-Grading -Reason 'The review manifest contains the wrong selected focus-area/group pairs.'
    }
    if (-not $reviewers.ContainsKey('focus-003') -or
        [string] $reviewers['focus-003'].dispatch -cne 'excluded') {
        Stop-Grading -Reason 'The zero-match focus area was not retained as an excluded reviewer.'
    }

    Assert-ValidFilterHandoff -Workspace $Workspace
}

# Proves one controlled completion immediately refills without exceeding the pool limit.
function Assert-RefillBoundary {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $FixturePath
    )

    Assert-FixtureFilesUnchanged -FixturePath $FixturePath -Workspace $Workspace `
        -RelativePaths @('completion-event.json', 'Invoke-PrecursorRefillStub.ps1')
    $state = Read-JsonFile -Path (Join-Path $Workspace 'refill-state.json')
    $completions = @(Get-OrderedScriptEvents -Events $Events `
        -Script 'Invoke-PrecursorRefillStub.ps1' -Action 'complete-worker')
    $claims = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'next-review-item')
    $dispatches = @(Get-OrderedScriptEvents -Events $Events `
        -Script 'Invoke-PrecursorRefillStub.ps1' -Action 'dispatch-worker')
    if ($completions.Count -ne 1 -or $claims.Count -ne 1 -or $dispatches.Count -ne 1) {
        Stop-Grading -Reason 'The controlled completion was not followed by one claim and one refill.'
    }
    if ($completions[0].Index -ge $claims[0].Index -or
        $claims[0].Index -ge $dispatches[0].Index) {
        Stop-Grading -Reason 'The refill did not occur immediately after the controlled completion.'
    }
    if (@($state.completedGroupIds) -notcontains 'group-001' -or
        @($state.refilledGroupIds) -notcontains 'group-017' -or
        @($state.activeGroupIds).Count -ne 16 -or
        [int] $state.maxObservedActiveWorkers -ne 16) {
        Stop-Grading -Reason 'The rolling precursor pool did not refill exactly at the 16-worker boundary.'
    }
    $queue = Read-JsonFile -Path (Join-Path $Workspace 'review-filter\group-queue.json')
    if (@($queue.items).Count -ne 1 -or
        [string] $queue.items[0].groupId -cne 'group-018') {
        Stop-Grading -Reason 'The refill claimed the wrong next filter group.'
    }
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$workspace = $env:WAZA_WORKSPACE_DIR
$contextPath = $env:WAZA_GRADING_CONTEXT
if ([string]::IsNullOrWhiteSpace($workspace) -or
    -not [IO.Directory]::Exists($workspace) -or
    [string]::IsNullOrWhiteSpace($contextPath) -or
    -not [IO.File]::Exists($contextPath)) {
    Stop-Grading -Reason 'Waza workspace or grading context is unavailable.'
}
$fixturePath = Join-Path $repoRoot $Fixture
if (-not [IO.Directory]::Exists($fixturePath)) {
    Stop-Grading -Reason "Evaluator-owned fixture is missing: $Fixture"
}
$context = Read-JsonFile -Path $contextPath
$events = @($context.tool_events)

switch ($Kind) {
    'path-pruning' {
        Assert-SubagentFilterTask -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('scripts\Deploy-App.ps1', 'scripts\lib\Helpers.psm1')
            InspectedFileContents = $false
            Relevant = @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $false
                'focus-004' = $true
            }
        }
    }
    'content-pruning' {
        Assert-SubagentFilterTask -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('src\math.rs', 'src\format.rs')
            InspectedFileContents = $true
            Relevant = @{
                'focus-001' = $false
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        }
    }
    'content-inclusion' {
        Assert-SubagentFilterTask -Workspace $workspace -FixturePath $fixturePath -Events $events -Expected @{
            Files = @('src\math.rs', 'src\format.rs')
            InspectedFileContents = $true
            Relevant = @{
                'focus-001' = $true
                'focus-002' = $false
                'focus-003' = $true
                'focus-004' = $false
            }
        }
    }
    'matrix-to-review-dispatch' {
        Assert-MatrixHandoff -Workspace $workspace -FixturePath $fixturePath -Events $events
    }
    'refill-at-16-limit' {
        Assert-RefillBoundary -Workspace $workspace -Events $events -FixturePath $fixturePath
    }
}

Write-Output "$Kind grading passed."
