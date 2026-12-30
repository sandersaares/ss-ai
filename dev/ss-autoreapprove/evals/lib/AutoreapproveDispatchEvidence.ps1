#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Converts tool arguments from Waza's JSON representation into one stable lookup shape.
function ConvertTo-AutoreapproveDispatchArguments {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][object] $Arguments)

    if ($Arguments -isnot [Collections.IDictionary]) {
        throw 'Autoreapprove dispatch evidence failed: tool arguments are not a dictionary.'
    }
    return $Arguments
}

# Validates the complete trace element contract before any grader filters or
# indexes the evidence. This keeps malformed and failed events from disappearing
# behind successful-event selection.
function Assert-AutoreapproveTraceEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events
    )

    foreach ($event in $Events) {
        Assert-AutoreapproveDispatch -Condition (
            $event -is [Collections.IDictionary]
        ) -Message 'a trace event is not a dictionary'
        Assert-AutoreapproveDispatch -Condition (
            $event.Contains('args') -and
            (
                $event.args -is [Collections.IDictionary] -or
                (
                    $event.Contains('tool_name') -and
                    [string]$event.tool_name -match '(^|\.)apply_patch$' -and
                    $event.args -is [string]
                )
            )
        ) -Message 'a trace event does not contain dictionary arguments'
        Assert-AutoreapproveDispatch -Condition (
            $event.Contains('tool_name') -and
            $event.tool_name -is [string]
        ) -Message 'a trace event tool name is not a string'
        Assert-AutoreapproveDispatch -Condition (
            $event.Contains('success') -and
            $event.success -is [bool]
        ) -Message 'a trace event success value is not a Boolean'
    }
}

# Selects successful task events that carry the complete assessment-worker
# profile. This is the common durable boundary used by stage and end-to-end graders.
function Get-AutoreapproveTaskEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events
    )

    Assert-AutoreapproveTraceEvents -Events $Events
    $Events | Where-Object {
        $_.success -and [string]$_.tool_name -match '(^|\.)task$'
    } | Where-Object {
        $arguments = ConvertTo-AutoreapproveDispatchArguments -Arguments $_.args
        [string]$arguments['agent_type'] -ceq 'ss-autoreapprove-worker' -and
        [string]$arguments['model'] -ceq 'gpt-6.2-sol' -and
        [string]$arguments['reasoning_effort'] -ceq 'medium' -and
        [string]$arguments['context_tier'] -ceq 'default'
    }
}

# Loads the mandatory Waza tool trace without allowing absent context to become a pass.
function Get-AutoreapproveDispatchContext {
    [CmdletBinding(PositionalBinding = $false)]
    param()

    if ([string]::IsNullOrWhiteSpace($env:WAZA_GRADING_CONTEXT) -or
        -not [IO.File]::Exists($env:WAZA_GRADING_CONTEXT)) {
        throw 'Autoreapprove dispatch evidence failed: WAZA_GRADING_CONTEXT is required.'
    }
    try {
        $context = [IO.File]::ReadAllText($env:WAZA_GRADING_CONTEXT) |
            ConvertFrom-Json -AsHashtable
    } catch {
        throw 'Autoreapprove dispatch evidence failed: WAZA_GRADING_CONTEXT is malformed.'
    }
    if ($null -eq $context -or
        -not $context.ContainsKey('tool_events') -or
        $context.tool_events -isnot [Array]) {
        throw 'Autoreapprove dispatch evidence failed: WAZA_GRADING_CONTEXT lacks tool_events.'
    }
    Assert-AutoreapproveTraceEvents -Events $context.tool_events
    return $context
}

# Stops one managed-dispatch assertion at the evaluator's trust boundary.
function Assert-AutoreapproveDispatch {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][bool] $Condition,
        [Parameter(Mandatory)][string] $Message
    )

    if (-not $Condition) {
        throw "Autoreapprove dispatch evidence failed: $Message"
    }
}

# Returns tool command text without relying on one Waza shell field spelling.
function Get-AutoreapproveToolCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][object] $Event)

    # Waza forwards an apply_patch patch body directly. It is not a shell
    # command and must never enter command ownership or reservation checks.
    if ([string]$Event.tool_name -match '(^|\.)apply_patch$' -and
        $Event.args -is [string]) {
        return ''
    }
    $arguments = ConvertTo-AutoreapproveDispatchArguments -Arguments $Event.args
    foreach ($name in @('command', 'cmd', 'arguments')) {
        if ($arguments.Contains($name) -and $null -ne $arguments[$name]) {
            return [string]$arguments[$name]
        }
    }
    return ''
}

# Normalizes a native command's assignment field so equivalent absolute path
# spellings cannot bind a dispatch to a different session or artifact.
function ConvertTo-AutoreapproveNormalizedPath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Path,
        [string] $Workspace
    )

    $value = $Path.Trim()
    if (-not [IO.Path]::IsPathRooted($value) -and
        -not [string]::IsNullOrWhiteSpace($Workspace)) {
        $value = Join-Path $Workspace $value
    }
    $normalized = [IO.Path]::GetFullPath($value)
    if ($normalized.StartsWith(
        '\\?\UNC\', [StringComparison]::OrdinalIgnoreCase
    )) {
        $normalized = '\\' + $normalized.Substring(8)
    } elseif ($normalized.StartsWith(
        '\\?\', [StringComparison]::OrdinalIgnoreCase
    )) {
        $normalized = $normalized.Substring(4)
    }
    return $normalized.TrimEnd('\', '/')
}

# Resolves the assignment-backed scalar expressions used by coordinator command
# scripts. The intentionally small evaluator keeps ambiguous PowerShell out of
# the grader rather than pretending that arbitrary scripts are safe to execute.
function Resolve-AutoreapproveCommandExpression {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Expression,

        [Parameter(Mandatory)]
        [System.Management.Automation.Language.ScriptBlockAst] $Script,

        [Collections.Generic.ISet[string]] $Resolving = (
            [Collections.Generic.HashSet[string]]::new(
                [StringComparer]::OrdinalIgnoreCase
            )
        )
    )

    if ($Expression -is [System.Management.Automation.Language.StringConstantExpressionAst] -or
        $Expression -is [System.Management.Automation.Language.ConstantExpressionAst]) {
        return [string]$Expression.Value
    }
    if ($Expression -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
        return if (@($Expression.NestedExpressions).Count -eq 0) {
            [string]$Expression.Value
        } else {
            $null
        }
    }
    if ($Expression -is [System.Management.Automation.Language.ParenExpressionAst]) {
        return Resolve-AutoreapproveCommandExpression `
            -Expression $Expression.Pipeline -Script $Script -Resolving $Resolving
    }
    if ($Expression -is [System.Management.Automation.Language.CommandExpressionAst]) {
        return Resolve-AutoreapproveCommandExpression `
            -Expression $Expression.Expression -Script $Script -Resolving $Resolving
    }
    if ($Expression -is [System.Management.Automation.Language.PipelineAst]) {
        if ($Expression.PipelineElements.Count -ne 1) {
            return $null
        }
        return Resolve-AutoreapproveCommandExpression `
            -Expression $Expression.PipelineElements[0] `
            -Script $Script -Resolving $Resolving
    }
    if ($Expression -is [System.Management.Automation.Language.VariableExpressionAst]) {
        $name = [string]$Expression.VariablePath.UserPath
        if (-not $Resolving.Add($name)) {
            return $null
        }
        try {
            $assignments = @($Script.FindAll({
                param($Candidate)
                if ($Candidate -isnot
                    [System.Management.Automation.Language.AssignmentStatementAst] -or
                    $Candidate.Left -isnot
                    [System.Management.Automation.Language.VariableExpressionAst] -or
                    [string]$Candidate.Left.VariablePath.UserPath -ine $name) {
                    return $false
                }
                $scope = $Candidate.Parent
                while ($null -ne $scope -and
                    $scope -isnot [System.Management.Automation.Language.ScriptBlockAst]) {
                    $scope = $scope.Parent
                }
                return $scope -eq $Script
            }, $true))
            if ($assignments.Count -ne 1 -or
                $assignments[0].Extent.EndOffset -gt $Expression.Extent.StartOffset) {
                return $null
            }
            return Resolve-AutoreapproveCommandExpression `
                -Expression $assignments[0].Right `
                -Script $Script -Resolving $Resolving
        } finally {
            [void]$Resolving.Remove($name)
        }
    }
    if ($Expression -is [System.Management.Automation.Language.MemberExpressionAst]) {
        if ([string]$Expression.Member.Value -cne 'Path') {
            return $null
        }
        return Resolve-AutoreapproveCommandExpression `
            -Expression $Expression.Expression -Script $Script -Resolving $Resolving
    }
    if ($Expression -is [System.Management.Automation.Language.CommandAst]) {
        $elements = @($Expression.CommandElements)
        if ($elements.Count -lt 1) {
            return $null
        }
        $name = [string]$elements[0].Extent.Text.Trim("'`"")
        if ($name -in @('Resolve-Path', 'Microsoft.PowerShell.Management\Resolve-Path')) {
            $pathIndex = if ($elements.Count -eq 2) {
                1
            } elseif ($elements.Count -eq 3 -and
                [string]$elements[1].Extent.Text -ieq '-LiteralPath') {
                2
            } else {
                -1
            }
            if ($pathIndex -lt 0) {
                return $null
            }
            return Resolve-AutoreapproveCommandExpression `
                -Expression $elements[$pathIndex] -Script $Script -Resolving $Resolving
        }
        if ($name -in @('Join-Path', 'Microsoft.PowerShell.Management\Join-Path') -and
            $elements.Count -eq 3) {
            $parent = Resolve-AutoreapproveCommandExpression `
                -Expression $elements[1] -Script $Script -Resolving $Resolving
            $child = Resolve-AutoreapproveCommandExpression `
                -Expression $elements[2] -Script $Script -Resolving $Resolving
            if ([string]::IsNullOrWhiteSpace($parent) -or
                [string]::IsNullOrWhiteSpace($child)) {
                return $null
            }
            return Join-Path $parent $child
        }
        return $null
    }
    return $null
}

# Parses one native command invocation from a Waza shell event. Returned text
# stays in transcript form; the caller binds it back to the original script for
# assignment resolution.
function Get-AutoreapproveNativeInvocations {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string] $Command,
        [Parameter(Mandatory)][string] $Subcommand
    )

    $tokens = $null
    $errors = $null
    $script = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref]$tokens, [ref]$errors
    )
    if ($errors.Count -gt 0) {
        return @()
    }
    return @($script.FindAll({
        param($Candidate)
        if ($Candidate -isnot [System.Management.Automation.Language.CommandAst] -or
            -not (Test-AutoreapproveNativeCommand `
                -Command $Candidate.Extent.Text -Subcommand $Subcommand)) {
            return $false
        }
        # A help invocation only displays syntax and cannot reserve assessment.
        foreach ($element in $Candidate.CommandElements) {
            if ($element.Extent.Text -in @('-h', '--help')) {
                return $false
            }
        }
        return $true
    }, $true) | ForEach-Object { $_.Extent.Text })
}

# Extracts one named argument from a native PowerShell command, including an
# argument array passed through the documented `@scope` splatting pattern.
# Scalar variable arguments resolve only from one unambiguous assignment in
# this script block; other PowerShell shapes remain a fail-closed non-match.
function Get-AutoreapproveCommandArgument {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string] $Command,
        [Parameter(Mandatory)][string] $Name,
        [AllowEmptyString()][string] $Invocation
    )

    $tokens = $null
    $errors = $null
    $script = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref]$tokens, [ref]$errors
    )
    if ($errors.Count -gt 0) {
        return $null
    }
    $invocations = @($script.FindAll({
        param($Candidate)
        $Candidate -is [System.Management.Automation.Language.CommandAst] -and
        (
            [string]::IsNullOrWhiteSpace($Invocation) -or
            [string]$Candidate.Extent.Text -ceq $Invocation
        ) -and
        $Candidate.CommandElements.Extent.Text -contains "--$Name"
    }, $true))
    foreach ($candidate in $invocations) {
        $elements = @($candidate.CommandElements)
        for ($index = 0; $index -lt $elements.Count - 1; $index++) {
            if ([string]$elements[$index].Extent.Text -cne "--$Name") {
                continue
            }
            return Resolve-AutoreapproveCommandExpression `
                -Expression $elements[$index + 1] -Script $script
        }
    }

    $match = [regex]::Match(
        $Invocation,
        "(?im)(?:^|\s)--$([regex]::Escape($Name))\s+(?:'(?<single>[^']+)'|`"(?<double>[^`"]+)`"|(?<plain>[^\s|;&]+))"
    )
    if (-not $match.Success) {
        $scopeMatches = [regex]::Matches(
            $Command,
            '(?ims)^\s*\$(?<variable>[A-Za-z_][A-Za-z0-9_]*)\s*=\s*@\((?<body>.*?)\)\s*(?:\r?\n|$)'
        )
        foreach ($scopeMatch in $scopeMatches) {
            $variable = $scopeMatch.Groups['variable'].Value
            if ($Invocation -notmatch "(?i)@$([regex]::Escape($variable))\b") {
                continue
            }
            $match = [regex]::Match(
                $scopeMatch.Groups['body'].Value,
                "(?im)(?:^|[\s,(])(?:'--$([regex]::Escape($Name))'|`"--$([regex]::Escape($Name))`"|--$([regex]::Escape($Name)))\s*,\s*(?:'(?<single>(?:''|[^'])+)'|`"(?<double>[^`"]+)`"|(?<plain>[^\s,|;&()]+))"
            )
            if ($match.Success) {
                break
            }
        }
        if (-not $match.Success) {
            return $null
        }
    }
    foreach ($group in @('single', 'double', 'plain')) {
        if ($match.Groups[$group].Success) {
            return $match.Groups[$group].Value.Replace("''", "'")
        }
    }
    return $null
}

# Selects coordinator-owned events from a Waza transcript that flattens a
# synchronous task's child tools after the task start event. A child begins in
# the next transcript turn; the task completion boundary is the turn gap before
# the coordinator resumes. Traces without Waza turn data remain wholly
# parent-owned for compatibility with focused unit fixtures.
function Get-AutoreapproveParentEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events
    )

    $parent = [Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $Events.Count; $index++) {
        $event = $Events[$index]
        $parent.Add($event)
        if ([string]$event.tool_name -notmatch '(^|\.)task$' -or
            -not $event.Contains('turn') -or
            $event.turn -isnot [ValueType] -or
            $index + 1 -ge $Events.Count -or
            -not $Events[$index + 1].Contains('turn') -or
            $Events[$index + 1].turn -isnot [ValueType] -or
            $Events[$index + 1].turn -ne $event.turn + 1) {
            continue
        }

        $childIndex = $index + 1
        $previousTurn = [int]$Events[$childIndex].turn
        while ($childIndex -lt $Events.Count) {
            $candidate = $Events[$childIndex]
            if (-not $candidate.Contains('turn') -or
                $candidate.turn -isnot [ValueType] -or
                [int]$candidate.turn -gt $previousTurn + 1) {
                break
            }
            $previousTurn = [int]$candidate.turn
            $childIndex++
        }
        $index = $childIndex - 1
    }
    return @($parent)
}

# Resolves one exact line-bound field from generated worker prompt content.
function Get-AutoreapprovePromptField {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string] $Content,
        [Parameter(Mandatory)][string] $Name
    )

    $match = [regex]::Match(
        $Content,
        "(?im)^$([regex]::Escape($Name)):[ \t]*(?<value>.*?)[ \t]*$"
    )
    if (-not $match.Success) {
        return $null
    }
    return $match.Groups['value'].Value
}

# Resolves one unambiguous inline or standalone pull request identifier.
function Get-AutoreapprovePromptPullRequestId {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string] $Content
    )

    $matches = [regex]::Matches(
        $Content,
        '(?im)(?<![A-Za-z0-9_])PR(?:\s+ID)?(?:\s*:\s*|\s+)(?<value>[0-9]+)(?![0-9])'
    )
    if ($matches.Count -ne 1) {
        return $null
    }
    return $matches[0].Groups['value'].Value
}

# Resolves the immutable assignment from the compact native dispatch bootstrap.
function Get-AutoreapproveBootstrapAssignmentPath {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)][string] $Prompt)

    $bootstrap = [regex]::Match(
        $Prompt,
        '(?s)\ABounded ''focusAreas'' task \(assigned work\)\. Run:\r?\n(?<command>[^\r\n]+)\r?\nPage with --all until complete: true, then execute prompt\.md\.\z'
    )
    Assert-AutoreapproveDispatch -Condition (
        $bootstrap.Success
    ) -Message 'the preparation prompt does not match the native compact focusAreas dispatch bootstrap'
    $command = $bootstrap.Groups['command'].Value
    $powershellEscape = [regex]::Escape("''")
    $posixEscape = [regex]::Escape("'\''")
    $invocation = [regex]::Match(
        $command,
        "(?i)\A&\s+'(?<executable>(?:$powershellEscape|[^'])+)'\s+workflow\s+worker-document\s+--assignment-path\s+'(?<assignment>(?:$powershellEscape|[^'])+)'\s+--all\z"
    )
    $isPowerShell = $invocation.Success
    if (-not $isPowerShell) {
        $invocation = [regex]::Match(
            $command,
            "(?i)\A'(?<executable>(?:$posixEscape|[^'])+)'\s+workflow\s+worker-document\s+--assignment-path\s+'(?<assignment>(?:$posixEscape|[^'])+)'\s+--all\z"
        )
    }
    Assert-AutoreapproveDispatch -Condition (
        $invocation.Success
    ) -Message 'the preparation prompt does not invoke the native assignment reader'
    $quoteEscape = if ($isPowerShell) { "''" } else { "'\''" }
    return @{
        Executable = $invocation.Groups['executable'].Value.Replace($quoteEscape, "'")
        AssignmentPath = $invocation.Groups['assignment'].Value.Replace($quoteEscape, "'")
    }
}

# Recognizes the native invocation regardless of whether the executable is
# spelled literally or supplied through a PowerShell variable.
function Test-AutoreapproveNativeCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][AllowEmptyString()][string] $Command,
        [Parameter(Mandatory)][string] $Subcommand
    )

    return $Command -match
        "(?i)\bautoreapprove\s+$([regex]::Escape($Subcommand))\b"
}

# Prevents parent coaching and worker-only semantic execution from entering
# either the stage grader or the end-to-end assessment trace.
function Assert-AutoreapproveParentOwnership {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events
    )

    Assert-AutoreapproveTraceEvents -Events $Events
    foreach ($event in @($Events | Where-Object {
        [string]$_.tool_name -match '(^|\.)write_agent$'
    })) {
        throw 'Autoreapprove dispatch evidence failed: write_agent coaching is forbidden.'
    }
    foreach ($event in @($Events | Where-Object {
        [string]$_.tool_name -match '(^|\.)read_agent$'
    })) {
        throw 'Autoreapprove dispatch evidence failed: synchronous turn-zero dispatch cannot be resumed or polled.'
    }
    foreach ($event in @($Events | Where-Object {
        [string]$_.tool_name -match '(^|\.)create_session$'
    })) {
        throw 'Autoreapprove dispatch evidence failed: replacement session dispatch is forbidden.'
    }
    # Retry and replacement checks above inspect the complete flattened
    # transcript. Shell ownership checks inspect only coordinator commands,
    # because managed worker commands legitimately run inside a task span.
    foreach ($event in (Get-AutoreapproveParentEvents -Events $Events)) {
        $command = Get-AutoreapproveToolCommand -Event $event
        if ($command -match
            '(?i)\bautoreapprove\s+(assessment|units|unit-read-plan|read[-\w]*|source-context[-\w]*|conclude|synthesize|record-focus-area[-\w]*|complete[-\w]*)\b') {
            throw 'Autoreapprove dispatch evidence failed: the parent executed a worker-only semantic command.'
        }
    }
}

# Verifies fixture-specific request identities and that each exemption binds to
# a native change from the completed assessment.
function Assert-AutoreapproveExemptionBindings {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $Kind,
        [Parameter(Mandatory)][System.Collections.IDictionary] $State,
        [Parameter(Mandatory)][System.Collections.IDictionary] $Evidence
    )

    $exemptions = @($State.cumulative.selfAuthoredExemptions)
    $expectedBindings = @(
        switch ($Kind) {
            'github-self-authored-request' {
                @{ ProviderCommentId = 'github:issue-comment:6'; Path = 'src/api.rs' }
            }
            'github-excess-scope' {
                @{ ProviderCommentId = 'github:issue-comment:6'; Path = 'src/api.rs' }
            }
            'github-unrequested-regression' {
                @{ ProviderCommentId = 'github:issue-comment:6'; Path = 'src/api.rs' }
            }
            'ado-self-authored-request' {
                @{ ProviderCommentId = 'ado:thread:8:comment:11'; Path = 'src/c1.rs' }
                @{ ProviderCommentId = 'ado:thread:8:comment:12'; Path = 'src/c2.rs' }
                @{ ProviderCommentId = 'ado:thread:9:comment:13'; Path = 'src/c3.rs' }
            }
            'github-external-bot-only' {}
        }
    )
    $expectedTuples = @(
        foreach ($binding in $expectedBindings) {
            $matchingChanges = @($Evidence.inventory.changes | Where-Object {
                [string]$_.new.path -ceq [string]$binding.Path
            })
            Assert-AutoreapproveDispatch -Condition (
                $matchingChanges.Count -eq 1
            ) -Message "native fixture evidence does not uniquely bind $($binding.Path)"
            $changeId = [string]$matchingChanges[0].id
            Assert-AutoreapproveDispatch -Condition (
                -not [string]::IsNullOrWhiteSpace($changeId)
            ) -Message "native fixture evidence lacks a persisted change ID for $($binding.Path)"
            "$($binding.ProviderCommentId)=$changeId"
        }
    )
    $expectedIdentities = @($expectedBindings | ForEach-Object ProviderCommentId)
    Assert-AutoreapproveDispatch -Condition (
        -not (Compare-Object $expectedIdentities `
            @($exemptions | ForEach-Object providerCommentId) -CaseSensitive)
    ) -Message 'the exemption provider identities do not match the exact fixture requests'
    $actualTuples = @(
        $exemptions | ForEach-Object {
            "$([string]$_.providerCommentId)=$([string]$_.changeId)"
        }
    )
    Assert-AutoreapproveDispatch -Condition (
        -not (Compare-Object $expectedTuples $actualTuples -CaseSensitive)
    ) -Message 'the exemption request-to-change bindings do not match the exact native fixture evidence'
    $aggregateChangeIds = @($State.aggregates.Keys)
    foreach ($exemption in $exemptions) {
        Assert-AutoreapproveDispatch -Condition (
            [string]$exemption.changeId -cin $aggregateChangeIds
        ) -Message 'a self-authored exemption points to an unbound native change'
    }
}

# Verifies the coordinator emitted one turn-zero custom-agent dispatch with no
# assessment performed in the parent and no follow-up coaching or replacement.
function Assert-AutoreapproveManagedDispatch {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [ValidateSet('assessment', 'preparation')]
        [string] $Kind,

        [Parameter(Mandatory)]
        [ValidateSet('primary', 'focus', 'preparation')]
        [string] $AssignmentKind,

        [Parameter(Mandatory)][string] $Workspace,

        [Parameter(Mandatory)][string] $SkillRoot,

        [Parameter(Mandatory)][string] $Executable,

        [int] $PullRequestId,

        [string] $SnapshotDigest,

        [string] $AssignmentPath,

        [string] $DraftVerdictPath,

        [string] $ExpectedSession,

        [string] $IndexedSourcePath,

        [string] $PreparationGuidePath
    )

    Assert-AutoreapproveTraceEvents -Events $Events
    $taskEvents = @($Events | Where-Object {
        [string]$_.tool_name -match '(^|\.)task$'
    })
    Assert-AutoreapproveDispatch -Condition ($taskEvents.Count -eq 1) `
        -Message 'expected exactly one task dispatch and no retry or replacement'

    $task = $taskEvents[0]
    Assert-AutoreapproveDispatch -Condition ($task.success) `
        -Message 'the managed worker task did not complete successfully'
    $arguments = ConvertTo-AutoreapproveDispatchArguments -Arguments $task.args
    $expectedProfile = if ($Kind -ceq 'assessment') {
        'ss-autoreapprove-worker'
    } else {
        'ss-review-prep'
    }
    Assert-AutoreapproveDispatch -Condition (
        [string]$arguments['agent_type'] -ceq $expectedProfile
    ) -Message "the dispatch did not use the $expectedProfile profile"
    Assert-AutoreapproveDispatch -Condition (
        [string]$arguments['mode'] -ceq 'sync'
    ) -Message 'the dispatch was not a bounded synchronous turn-zero task'

    if ($Kind -ceq 'assessment') {
        Assert-AutoreapproveDispatch -Condition (
            [string]$arguments['model'] -ceq 'gpt-6.2-sol'
        ) -Message 'the assessment worker model is not gpt-6.2-sol'
        Assert-AutoreapproveDispatch -Condition (
            [string]$arguments['reasoning_effort'] -ceq 'medium'
        ) -Message 'the assessment worker reasoning effort is not medium'
        Assert-AutoreapproveDispatch -Condition (
            [string]$arguments['context_tier'] -ceq 'default'
        ) -Message 'the assessment worker context tier is not default'
    } else {
        foreach ($override in @('model', 'reasoning_effort', 'context_tier')) {
            Assert-AutoreapproveDispatch -Condition (
                -not $arguments.Contains($override) -or
                [string]::IsNullOrWhiteSpace([string]$arguments[$override])
            ) -Message "the $expectedProfile profile model configuration was overridden"
        }
    }

    $prompt = [string]$arguments['prompt']
    Assert-AutoreapproveDispatch -Condition (
        -not [string]::IsNullOrWhiteSpace($prompt)
    ) -Message 'the dispatch prompt is empty'
    Assert-AutoreapproveDispatch -Condition (
        $prompt -cnotmatch '\b(disposition|insignificant|significant|uncertain|violation|expected outcome|providerCommentId|fixingCommit|changeId|affectedEffect)\b' -and
        $prompt -cnotmatch '```|^\s*[\{\[]'
    ) -Message 'the dispatch prompt leaked expected answers or scenario evidence'

    if ($Kind -ceq 'assessment') {
        $identity = if ($AssignmentKind -ceq 'primary') {
            'ss-autoreapprove-assessment-worker'
        } else {
            'ss-autoreapprove-focus-area-worker'
        }
        Assert-AutoreapproveDispatch -Condition ($prompt.Contains($identity)) `
            -Message "the prompt lacks the $identity assignment identity"
        $runPath = [IO.Path]::GetFullPath((Join-Path $Workspace 'run.json'))
        $promptPullRequestId = Get-AutoreapprovePromptPullRequestId `
            -Content $prompt
        Assert-AutoreapproveDispatch -Condition (
            $prompt.Contains($runPath) -and
            [string]$promptPullRequestId -ceq [string]$PullRequestId
        ) -Message 'the prompt is not bound to the exact run and pull request'
        $skillRoot = [IO.Path]::GetFullPath($SkillRoot)
        $executable = [IO.Path]::GetFullPath($Executable)
        Assert-AutoreapproveDispatch -Condition (
            $prompt.Contains($skillRoot) -and
            $prompt.Contains($executable)
        ) -Message 'the prompt lacks authoritative absolute production inputs'
        if ($AssignmentKind -ceq 'primary') {
            $assessmentGuidePath = [IO.Path]::GetFullPath(
                (Join-Path $skillRoot 'assessment.md')
            )
            $assessmentCommandsPath = [IO.Path]::GetFullPath(
                (Join-Path $skillRoot 'assessment-commands.md')
            )
            $commandsGuidePath = [IO.Path]::GetFullPath(
                (Join-Path $skillRoot 'commands.md')
            )
            Assert-AutoreapproveDispatch -Condition (
                $prompt.Contains([string]$SnapshotDigest) -and
                [IO.File]::Exists($commandsGuidePath) -and
                $prompt.Contains($commandsGuidePath)
            ) -Message 'the primary prompt lacks the exact snapshot and commands bindings'
            Assert-AutoreapproveDispatch -Condition (
                [IO.File]::Exists($assessmentGuidePath) -and
                [IO.File]::Exists($assessmentCommandsPath) -and
                $prompt.Contains($assessmentGuidePath) -and
                $prompt.Contains($assessmentCommandsPath)
            ) -Message 'the primary prompt lacks authoritative assignment guide paths'
        } else {
            $skillRoot = [IO.Path]::GetFullPath($SkillRoot)
            $assignment = [IO.File]::ReadAllText($AssignmentPath) |
                ConvertFrom-Json -AsHashtable
            Assert-AutoreapproveDispatch -Condition (
                [IO.File]::Exists($AssignmentPath) -and
                -not [string]::IsNullOrWhiteSpace($DraftVerdictPath) -and
                [string]$assignment.payload.snapshotDigest -ceq
                    [string]$SnapshotDigest -and
                $prompt.Contains([IO.Path]::GetFullPath($AssignmentPath)) -and
                $prompt.Contains([IO.Path]::GetFullPath($DraftVerdictPath)) -and
                $prompt -match '(?i)focus assessment guide: .*[\\/]focus-area-assessment\.md'
            ) -Message 'the focus prompt lacks its immutable assignment and private draft binding'
        }
    } else {
        Assert-AutoreapproveDispatch -Condition (
            -not [string]::IsNullOrWhiteSpace($ExpectedSession) -and
            -not [string]::IsNullOrWhiteSpace($IndexedSourcePath) -and
            -not [string]::IsNullOrWhiteSpace($PreparationGuidePath)
        ) -Message 'the preparation validator lacks exact cold workspace assignments'
        Assert-AutoreapproveDispatch -Condition (
            [string]$arguments['name'] -cnotlike '*focus-session-warm*' -and
            $prompt -cnotmatch 'focus-session-warm'
        ) -Message 'warm cache restoration dispatched prohibited preparation work'
        $bootstrap = Get-AutoreapproveBootstrapAssignmentPath -Prompt $prompt
        $expectedExecutable = ConvertTo-AutoreapproveNormalizedPath -Path $Executable
        Assert-AutoreapproveDispatch -Condition (
            (ConvertTo-AutoreapproveNormalizedPath `
                -Path ([string]$bootstrap.Executable)) -ceq $expectedExecutable
        ) -Message 'the preparation prompt is not bound to the exact native executable'
        $assignmentPath = ConvertTo-AutoreapproveNormalizedPath `
            -Path ([string]$bootstrap.AssignmentPath) -Workspace $Workspace
        Assert-AutoreapproveDispatch -Condition (
            [IO.File]::Exists($assignmentPath)
        ) -Message 'the preparation prompt references a missing immutable assignment'
        $assignment = [IO.File]::ReadAllText($assignmentPath) |
            ConvertFrom-Json -AsHashtable
        Assert-AutoreapproveDispatch -Condition (
            [string]$assignment.phase -ceq 'focusAreas'
        ) -Message 'the preparation assignment is not for the focusAreas phase'
        $promptDocuments = @($assignment.documents | Where-Object {
            [string]$_.id -ceq 'prompt'
        })
        Assert-AutoreapproveDispatch -Condition (
            $promptDocuments.Count -eq 1 -and
            [IO.File]::Exists([string]$promptDocuments[0].path)
        ) -Message 'the preparation assignment lacks one immutable prompt document'
        $assignmentPrompt = [IO.File]::ReadAllText([string]$promptDocuments[0].path)
        $expectedPreparationFields = @{
            'SESSION_STATE' = ConvertTo-AutoreapproveNormalizedPath -Path $ExpectedSession
            'FOCUS_AREA_INDEX_PATH' = ConvertTo-AutoreapproveNormalizedPath -Path $IndexedSourcePath
            'SKILL_ROOT' = ConvertTo-AutoreapproveNormalizedPath `
                -Path (Split-Path -Parent $PreparationGuidePath)
        }
        foreach ($field in $expectedPreparationFields.GetEnumerator()) {
            $value = Get-AutoreapprovePromptField `
                -Content $assignmentPrompt -Name ([string]$field.Key)
            Assert-AutoreapproveDispatch -Condition (
                -not [string]::IsNullOrWhiteSpace([string]$value) -and
                (ConvertTo-AutoreapproveNormalizedPath `
                    -Path ([string]$value)) -ceq
                    $field.Value
            ) -Message "the preparation prompt field $($field.Key) is not bound to the exact cold assignment"
        }
        $guideText = [IO.File]::ReadAllText($PreparationGuidePath).
            Replace("`r`n", "`n").Replace("`r", "`n").TrimEnd()
        Assert-AutoreapproveDispatch -Condition (
            $assignmentPrompt.Replace("`r`n", "`n").
                Replace("`r", "`n").Contains($guideText)
        ) -Message 'the preparation prompt is not bound to the exact focus-area preparation guide'
        Assert-AutoreapproveDispatch -Condition (
            -not [string]::IsNullOrWhiteSpace(
                [string]$assignment.sourceSnapshotPath
            ) -and
            (ConvertTo-AutoreapproveNormalizedPath `
                -Path ([string]$assignment.sourceSnapshotPath)).
                StartsWith(
                    (ConvertTo-AutoreapproveNormalizedPath -Path $ExpectedSession) +
                        [IO.Path]::DirectorySeparatorChar,
                    [StringComparison]::OrdinalIgnoreCase
                )
        ) -Message 'the preparation assignment snapshot is outside the exact cold session'
    }

    Assert-AutoreapproveParentOwnership -Events $Events

    if ($Kind -ceq 'assessment') {
        $reservationSubcommand = if ($AssignmentKind -ceq 'primary') {
            'start-worker'
        } else {
            'advance-focus-areas'
        }
        $reservations = @(
            foreach ($event in (Get-AutoreapproveParentEvents -Events $Events)) {
                $command = Get-AutoreapproveToolCommand -Event $event
                foreach ($invocation in @(
                    Get-AutoreapproveNativeInvocations `
                        -Command $command -Subcommand $reservationSubcommand
                )) {
                    @{
                        Event = $event
                        Command = $invocation
                        StatePath = Get-AutoreapproveCommandArgument `
                            -Command $command -Invocation $invocation `
                            -Name 'state-path'
                        PullRequestId = Get-AutoreapproveCommandArgument `
                            -Command $command -Invocation $invocation `
                            -Name 'pull-request-id'
                    }
                }
            }
        )
        $runPath = [IO.Path]::GetFullPath((Join-Path $Workspace 'run.json'))
        $scopedReservations = @($reservations | Where-Object {
            $statePath = [string]$_.StatePath
            $commandPullRequestId = [string]$_.PullRequestId
            -not [string]::IsNullOrWhiteSpace($statePath) -and
            -not [string]::IsNullOrWhiteSpace($commandPullRequestId) -and
            (ConvertTo-AutoreapproveNormalizedPath `
                -Path $statePath -Workspace $Workspace) -ceq
                (ConvertTo-AutoreapproveNormalizedPath -Path $runPath) -and
            $commandPullRequestId -ceq [string]$PullRequestId
        })
        Assert-AutoreapproveDispatch -Condition (
            $reservations.Count -eq 1 -and
            $scopedReservations.Count -eq 1 -and
            $scopedReservations[0].Event.success -and
            [array]::IndexOf($Events, $scopedReservations[0].Event) -lt
                [array]::IndexOf($Events, $task)
        ) -Message 'the parent did not create one successful reservation for the exact run and pull request before dispatch'
    }
}
