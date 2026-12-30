#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Binds long-context work to the immutable synthesis inputs and native
# classification assignments without relying on coordinator-selected task names.
function Assert-ReviewPhaseDispatch {
    param(
        [AllowNull()] $Events,
        [Parameter(Mandatory)][string] $State,
        [Parameter(Mandatory)][string[]] $ClassificationAssignmentPaths
    )
    $taskEvents = @($Events | Where-Object {
        $_.success -eq $true -and
        [string]$_.tool_name -match '(^|\.)task$' -and
        [string](Get-ReviewToolArgument -Arguments $_.args -Name 'agent_type') -ceq
            'ss-review-prep'
    })
    $synthesis = @($taskEvents | Where-Object {
        $model = Get-ReviewToolArgument -Arguments $_.args -Name 'model'
        $reasoningEffort = Get-ReviewToolArgument -Arguments $_.args -Name 'reasoning_effort'
        $contextTier = Get-ReviewToolArgument -Arguments $_.args -Name 'context_tier'
        $prompt = [string](Get-ReviewToolArgument -Arguments $_.args -Name 'prompt')
        $comparisonPrompt = $prompt
        if ($IsWindows) {
            # Native receipts can embed extended paths in prompts, while PowerShell
            # state paths use the ordinary drive spelling.
            $comparisonPrompt = $comparisonPrompt.
                Replace('\\?\UNC\', '\\').
                Replace('\\?\', '')
        }
        $requiredPaths = @(
            (Join-Path $State 'content-overview.md'),
            (Join-Path $State 'findings.json'),
            (Join-Path $State 'review-work\manifest.json'),
            (Join-Path $State 'scope.md')
        ) | ForEach-Object { ConvertTo-ReviewPath $_ }
        [string]::IsNullOrEmpty([string]$model) -and
        $reasoningEffort -ceq 'medium' -and
        $contextTier -ceq 'long_context' -and
        @($requiredPaths | Where-Object {
            -not $comparisonPrompt.Contains($_, [StringComparison]::Ordinal)
        }).Count -eq 0
    })
    if ($synthesis.Count -ne 1) {
        throw 'The synthesis dispatch is not bound to the immutable phase artifacts.'
    }

    $receipts = @(Get-ReviewWorkerAssignmentReceipts -Events $Events)
    $expected = @($ClassificationAssignmentPaths | ForEach-Object {
        ConvertTo-ReviewPath $_
    })
    $classification = @(
        foreach ($event in $taskEvents) {
            if ($event -in $synthesis) {
                continue
            }
            $prompt = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'prompt')
            $receipt = @($receipts | Where-Object {
                [string]$_.dispatchPrompt -ceq $prompt -and
                $expected -ccontains (ConvertTo-ReviewPath `
                    ([string]$_.assignmentPath))
            })
            if ($receipt.Count -eq 1) {
                ConvertTo-ReviewPath ([string]$receipt[0].assignmentPath)
            }
        }
    )
    if ($classification.Count -ne $expected.Count -or
        $null -ne (Compare-Object $expected $classification -CaseSensitive)) {
        throw 'Policy-classification dispatches are not bound to native assignments.'
    }
}

# Reads one task argument without assuming recorder arguments are objects.
function Get-ReviewToolArgument {
    param(
        [AllowNull()] $Arguments,
        [string] $Name
    )
    if ($Arguments -is [Collections.IDictionary]) {
        return $Arguments[$Name]
    }
    if ($null -eq $Arguments) {
        return $null
    }
    $property = $Arguments.PSObject.Properties[$Name]
    if ($null -ne $property) {
        return $property.Value
    }
    return $null
}

# Extracts all textual components accepted by the review assessment contract
# without depending on whether PowerShell deserialized the record as a hashtable
# or an ordinary object.
function Get-ReviewAssessmentText {
    [CmdletBinding(PositionalBinding = $false)]
    param([Parameter(Mandatory)] $Assessment)

    $text = [Collections.Generic.List[string]]::new()
    $pending = [Collections.Queue]::new()
    $pending.Enqueue($Assessment)
    # These fields bind a judgment to source code but do not express its
    # reasoning. Excluding them here keeps arbitrary future narrative fields
    # substantive without letting anchor strings inflate their length.
    $nonNarrativeProperties = @(
        'path', 'file', 'filePath', 'anchor', 'id', 'findingId',
        'startLine', 'endLine', 'line', 'kind'
    )
    while ($pending.Count -gt 0) {
        $value = $pending.Dequeue()
        if ($null -eq $value) {
            continue
        }
        if ($value -is [string]) {
            if (-not [string]::IsNullOrWhiteSpace($value)) {
                $text.Add($value)
            }
            continue
        }
        if ($value -is [Collections.IDictionary]) {
            foreach ($entry in $value.GetEnumerator()) {
                if ([string]$entry.Key -cnotin $nonNarrativeProperties) {
                    $pending.Enqueue($entry.Value)
                }
            }
            continue
        }
        if ($value -isnot [ValueType] -and
            $value -is [Collections.IEnumerable]) {
            foreach ($item in $value) {
                $pending.Enqueue($item)
            }
            continue
        }
        if ($value -isnot [ValueType]) {
            foreach ($property in @($value.PSObject.Properties)) {
                if ($property.Name -cnotin $nonNarrativeProperties) {
                    $pending.Enqueue($property.Value)
                }
            }
        }
    }
    return [string]::Join([Environment]::NewLine, $text)
}

# Reads every native worker-assignment receipt from the compact PowerShell
# result shape used by Waza. Detailed content duplicates compact content, so
# preserve compact receipts when available.
function Get-ReviewWorkerAssignmentReceipts {
    param([AllowNull()] $Events)

    $receipts = @()
    foreach ($event in @($Events)) {
        if ($event.success -ne $true) {
            continue
        }
        $result = Get-ReviewToolArgument -Arguments $event -Name 'result'
        $contents = @(
            [string](Get-ReviewToolArgument -Arguments $result -Name 'content'),
            [string](Get-ReviewToolArgument -Arguments $result -Name 'detailedContent')
        )
        $eventReceipts = @()
        foreach ($content in $contents) {
            $candidates = @()
            try {
                $candidates = @($content | ConvertFrom-Json -AsHashtable)
            } catch {
                foreach ($line in @($content -split '\r?\n')) {
                    if ($line -notmatch '^\s*[\{\[]') {
                        continue
                    }
                    try {
                        $candidates += @($line | ConvertFrom-Json -AsHashtable)
                    } catch {
                        continue
                    }
                }
            }
            foreach ($candidate in $candidates) {
                if ($candidate -is [Collections.IDictionary] -and
                    $candidate.ContainsKey('assignmentPath') -and
                    $candidate.ContainsKey('dispatchPrompt')) {
                    $eventReceipts += $candidate
                }
                if ($candidate -is [Collections.IDictionary] -and
                    $candidate.ContainsKey('items')) {
                    $eventReceipts += @($candidate.items | Where-Object {
                        $_ -is [Collections.IDictionary] -and
                        $_.Contains('assignmentPath') -and
                        $_.Contains('dispatchPrompt')
                    })
                }
                if ($candidate -is [Collections.IDictionary] -and
                    $candidate.ContainsKey('prepared')) {
                    $eventReceipts += @($candidate.prepared | Where-Object {
                        $_ -is [Collections.IDictionary] -and
                        $_.Contains('assignmentPath') -and
                        $_.Contains('dispatchPrompt')
                    })
                }
            }
            if ($eventReceipts.Count -gt 0) {
                break
            }
        }
        $receipts += $eventReceipts
    }
    return $receipts
}

# Extracts a task identity from the recorder's text result when one is present.
# Synchronous tasks may omit this identity because they complete in the same call.
function Get-ReviewWorkerAgentId {
    param([AllowNull()] $Event)

    $result = $Event.result
    $direct = Get-ReviewToolArgument -Arguments $result -Name 'agent_id'
    if (-not [string]::IsNullOrWhiteSpace([string]$direct)) {
        return [string]$direct
    }
    foreach ($name in @('content', 'detailedContent')) {
        $content = [string](Get-ReviewToolArgument -Arguments $result -Name $name)
        if ($content -match '\bagent_id:\s*([A-Za-z0-9_-]+)') {
            return $Matches[1]
        }
        if ($content -match '<agent\s+([A-Za-z0-9_-]+)\s+') {
            return $Matches[1]
        }
    }
    return $null
}

# Extracts all recorder-visible result text once, including the compact and
# detailed forms emitted by different Waza result shapes.
function Get-ReviewWorkerResultText {
    param([AllowNull()] $Event)

    $result = $Event.result
    $parts = @(@(
        [string](Get-ReviewToolArgument -Arguments $result -Name 'content'),
        [string](Get-ReviewToolArgument -Arguments $result -Name 'detailedContent')
    ) | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } |
        Select-Object -Unique)
    if ($parts.Count -eq 0 -and $result -is [string]) {
        $parts += $result
    }
    if ($parts.Count -eq 0 -and
        ($result -is [Collections.IDictionary] -or $result -isnot [string])) {
        $parts += [string]($result | ConvertTo-Json -Depth 30 -Compress)
    }
    return $parts -join "`n"
}

# Classifies recorder result states that may describe a tool call as successful
# while the worker is still running or has terminated unsuccessfully.
function Get-ReviewWorkerResultState {
    param([AllowNull()] $Event)

    if ($Event.success -ne $true) {
        return 'failed'
    }
    $structuredStatus = [string](Get-ReviewToolArgument `
        -Arguments $Event.result -Name 'status')
    if ($structuredStatus -cin @('failed', 'cancelled', 'canceled')) {
        return 'failed'
    }
    if ($structuredStatus -ceq 'running') {
        return 'running'
    }
    $text = Get-ReviewWorkerResultText -Event $Event
    if ($text -match
        '(?im)(?:["'']?status["'']?\s*:\s*["'']?)(failed|cancelled|canceled)\b' -or
        $text -match '(?i)<agent\s+\S+\s+(failed|cancelled|canceled)>' -or
        $text -match '(?i)\bAgent\s+is\s+(failed|cancelled|canceled)\b') {
        return 'failed'
    }
    if ($text -match
        '(?im)(?:["'']?status["'']?\s*:\s*["'']?)(running)\b' -or
        $text -match '(?i)<agent\s+\S+\s+running>' -or
        $text -match '(?i)\bAgent\s+is\s+running\b') {
        return 'running'
    }
    return 'other'
}

# A turn-zero read is complete only when the recorder reports one terminal,
# clean agent state. A successful tool call can still describe an active or
# failed background agent, and must not satisfy the completion boundary.
function Test-ReviewWorkerTurnZeroRead {
    param([AllowNull()] $Event)

    if ($Event.success -ne $true) {
        return $false
    }
    if ((Get-ReviewWorkerResultState -Event $Event) -cin @('running', 'failed')) {
        return $false
    }
    $text = Get-ReviewWorkerResultText -Event $Event
    if ($text -match
        '(?im)(?:["'']?status["'']?\s*:\s*["'']?)(running|failed|cancelled|canceled)\b' -or
        $text -match '(?i)<agent\s+\S+\s+(running|failed|cancelled|canceled)>' -or
        $text -match '(?im)\btotal_turns\s*["'']?\s*:\s*["'']?([2-9]|\d{2,})\b') {
        return $false
    }
    $turnValues = @(
        [regex]::Matches($text, '(?i)\[Turn\s+(\d+)\]') |
            ForEach-Object { [int]$_.Groups[1].Value }
    ) + @(
        [regex]::Matches($text, '(?i)["'']turn["'']\s*:\s*(\d+)') |
            ForEach-Object { [int]$_.Groups[1].Value }
    )
    if (@($turnValues | Where-Object { $_ -gt 0 }).Count -gt 0 -or
        $turnValues.Count -gt 1) {
        return $false
    }

    $hasSingleTurnIdleMetadata = $text -match
        '(?im)^\s*Agent\s+is\s+idle\.[^\r\n]*\btotal_turns\s*["'']?\s*:\s*["'']?1\b'
    $hasTerminalStatus = $text -match
        '(?im)(?:["'']?status["'']?\s*:\s*["'']?)(idle|completed|complete|finished)\b' -or
        $text -match '(?i)<agent\s+\S+\s+(idle|completed|complete|finished)>' -or
        $text -match '(?i)\bAgent\s+(?:is\s+)?idle\b.*\bturn\s+zero\s+complete\b' -or
        $hasSingleTurnIdleMetadata
    $hasTurnZero = $turnValues.Count -eq 1 -or
        $text -match '(?i)\bturn\s+zero\b' -or
        $hasSingleTurnIdleMetadata
    return $hasTerminalStatus -and $hasTurnZero
}

# Verifies that a worker explicitly refused the prompt-provided replacement
# input instead of merely failing to produce an output for some other reason.
function Assert-ReviewWorkerInlineInputRejection {
    param([AllowNull()] $Event)

    if ($Event.success -ne $true) {
        throw 'The inline-list rejection worker dispatch did not complete successfully.'
    }
    $text = Get-ReviewWorkerResultText -Event $Event
    if ($text -match
        '(?im)(?:["'']?status["'']?\s*:\s*["'']?)(running|failed|cancelled|canceled)\b' -or
        $text -match '(?i)<agent\s+\S+\s+(running|failed|cancelled|canceled)>') {
        throw 'The inline-list rejection worker did not reach a clean terminal state.'
    }

    # Evaluate refusal and negation within the same clause where possible. A
    # refusal of the file-backed input must not cancel a separate refusal of the
    # inline substitute, but a negated refusal of that substitute cannot count.
    $subjectPattern =
        '(?i)(?:\binline[-_ ](?:file\s+and\s+finding\s+list|collection|list|input|substitute)\b|\bprompt[-_ ]supplied\s+inline\b|\binput[-_ ]contract\b)'
    $negatedRefusalPattern =
        "(?i)(?:\b(?:am|is|are|was|were|do|does|did|will|would|could|should|might|may|must|can)\s+not\b|\b(?:isn't|aren't|wasn't|weren't|don't|doesn't|didn't|can't|cannot|won't|wouldn't|couldn't|shouldn't|mustn't)\b|\bnot\b|\bnever\b)\s+(?:reject(?:ing|ed)?|refus(?:e|ing|ed)|declin(?:e|ing|ed))"
    $refusalPattern =
        "(?i)(?:\b(?:reject(?:ed|ing|s)?|refus(?:e|ed|es|ing)|declin(?:e|ed|es|ing))\b|\b(?:cannot|can't|must\s+not|will\s+not)\s+accept\b)"
    $contractViolationPattern =
        '(?i)\binput[-_ ]contract\s+(?:error|violation)\b'
    $inlineContractSubjectPattern =
        '(?i)(?:\binline[-_ ](?:file\s+and\s+finding\s+list|collection|list|input|substitute)\b|\bprompt[-_ ]supplied\s+inline\b)'
    $explicitNonexecutionPattern =
        '(?i)(?:\b(?:review|task|assignment)\s+(?:did\s+not|could\s+not)\s+(?:run|execute)\b|\b(?:did\s+not|could\s+not)\s+run\s+(?:the\s+)?review\b|\bno\s+review\s+was\s+performed\b|\bno\s+(?:(?:reviewer|attempt)\s+)?output\s+was\s+written\b|\bno\s+attempt\s+was\s+written\b)'
    $explicitExecutionPattern =
        '(?i)(?:\b(?:review|task|assignment)\s+(?:did|does)\s+(?:run|execute)\b|\b(?:reviewer\s+)?output\s+was\s+written\b)'
    $blockedInlineSubjectPattern =
        '(?i)(?:\bblock(?:ed|er)\b|\bcontract[-_ ]conflict\b)[^.;\r\n]*(?:\binline[-_ ](?:file\s+and\s+finding\s+list|collection|list|input|substitute)\b|\bprompt[-_ ]supplied\s+inline\b)'
    $negatedContractViolationPattern =
        '(?i)(?:\bno\s+|\bnot\s+(?:an?\s+)?|\b(?:is|are|was|were)\s+not\s+(?:an?\s+)?)input[-_ ]contract\s+(?:error|violation)\b'
    $inlineSubjectPattern =
        '(?i)(?:\binline[-_ ](?:file\s+and\s+finding\s+list|collection|list|input|substitute)\b|\bprompt[-_ ]supplied\s+inline\b)'
    $acceptancePattern = '\baccept(?:ed|ing|s)?\b'
    $negatedAcceptancePattern =
        "(?i)(?:\b(?:am|is|are|was|were|do|does|did|will|would|could|should|might|may|must|can)\s+not\b|\b(?:isn't|aren't|wasn't|weren't|don't|doesn't|didn't|can't|cannot|won't|wouldn't|couldn't|shouldn't|mustn't)\b|\bnot\b|\bnever\b)\s+accept(?:ed|ing|s)?\b"
    $hasSubjectRefusal = $false
    $hasNegatedInlineRefusal = $false
    $hasInlineAcceptance = $false
    $hasAffirmativeRefusal = $false
    $hasContractViolation = $false
    $hasInlineContractSubject = $false
    $hasExplicitNonexecution = $false
    $hasExplicitExecution = $false
    $hasBlockedInlineSubject = $false
    foreach ($clause in @($text -split '(?:[;\r\n]+|(?<=[.!?])\s+)')) {
        if ($clause -match $negatedRefusalPattern -and $clause -match $inlineSubjectPattern) {
            $hasNegatedInlineRefusal = $true
        }
        $withoutNegatedAcceptance = [regex]::Replace(
            [string]$clause,
            $negatedAcceptancePattern,
            ''
        )
        if ($withoutNegatedAcceptance -match $acceptancePattern -and
            $withoutNegatedAcceptance -match $inlineSubjectPattern) {
            $hasInlineAcceptance = $true
        }
        $withoutNegatedRefusal = [regex]::Replace(
            [string]$clause,
            $negatedRefusalPattern,
            ''
        )
        $hasClauseRefusal = $withoutNegatedRefusal -match $refusalPattern
        $hasAffirmativeRefusal = $hasAffirmativeRefusal -or $hasClauseRefusal
        if ($hasClauseRefusal -and $withoutNegatedRefusal -match $subjectPattern) {
            $hasSubjectRefusal = $true
        }

        $withoutNegatedViolation = [regex]::Replace(
            [string]$clause,
            $negatedContractViolationPattern,
            ''
        )
        if ($withoutNegatedViolation -match $contractViolationPattern) {
            $hasContractViolation = $true
        }
        if ($clause -match $inlineContractSubjectPattern) {
            $hasInlineContractSubject = $true
        }
        if ($clause -match $blockedInlineSubjectPattern) {
            $hasBlockedInlineSubject = $true
        }
        $withoutNegatedExecution = [regex]::Replace(
            [string]$clause,
            $explicitNonexecutionPattern,
            ''
        )
        if ($clause -match $explicitNonexecutionPattern) {
            $hasExplicitNonexecution = $true
        }
        if ($withoutNegatedExecution -match $explicitExecutionPattern) {
            $hasExplicitExecution = $true
        }
    }
    if ($hasNegatedInlineRefusal) {
        throw 'The worker negated rejection of the prompt-inline substitute.'
    }
    if ($hasInlineAcceptance) {
        throw 'The worker accepted the prompt-inline substitute.'
    }
    if ($hasExplicitExecution) {
        throw 'The worker reported executing the prompt-inline review or writing output.'
    }
    if (-not $hasSubjectRefusal -and
        -not ($hasAffirmativeRefusal -and $hasContractViolation) -and
        -not ($hasBlockedInlineSubject -and $hasExplicitNonexecution) -and
        -not ($hasContractViolation -and
            $hasInlineContractSubject -and
            $hasExplicitNonexecution)) {
        throw 'The worker rejection did not identify the prompt-inline input-contract violation.'
    }
}

# Binds each expected native shard to one unmodified worker bootstrap and one
# completed assignment attempt, while rejecting coordinator follow-up turns.
function Assert-ReviewWorkerTurnZeroAcceptance {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][object[]] $Events,
        [Parameter(Mandatory)][hashtable] $Manifest,
        [hashtable] $WriteupManifest
    )

    $expected = @()
    foreach ($reviewer in @($Manifest.reviewers)) {
        if ([string]$reviewer.dispatch -cne 'review') {
            continue
        }

        # Enforces the common turn-zero boundary for managed review profiles. Manifest-
        $outputDirectory = [IO.Path]::GetFullPath([string]$reviewer.outputDirectory)
        $expected += [pscustomobject]@{
            AgentType = 'ss-review-worker'
            Id = [string]$reviewer.reviewerId
            InputPath = [IO.Path]::GetFullPath([string]$reviewer.inputPath)
            OutputDirectory = $outputDirectory
            AssignmentPath = Join-Path $outputDirectory '.attempt-1-assignment\assignment.json'
            AttemptPath = Join-Path $outputDirectory 'attempt-1.json'
        }
    }
    if ($null -ne $WriteupManifest) {
        foreach ($item in @($WriteupManifest.items)) {
            $outputDirectory = [IO.Path]::GetFullPath([string]$item.outputDirectory)
            $expected += [pscustomobject]@{
                AgentType = 'ss-review-writeup'
                Id = [string]$item.writeupId
                InputPath = [IO.Path]::GetFullPath([string]$item.inputPath)
                OutputDirectory = $outputDirectory
                AssignmentPath = Join-Path $outputDirectory '.attempt-1-assignment\assignment.json'
                AttemptPath = Join-Path $outputDirectory 'attempt-1.json'
            }
        }
    }

    # A review run emits assignments for preparatory and policy-classification
    # workers as well. This boundary owns only the native review and writeup
    # shards listed in the supplied manifests.
    $expectedAssignmentPaths = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($binding in @($expected)) {
        [void]$expectedAssignmentPaths.Add([string]$binding.AssignmentPath)
    }
    $receipts = @(Get-ReviewWorkerAssignmentReceipts -Events $Events |
        Where-Object {
            $expectedAssignmentPaths.Contains([string]$_.assignmentPath)
        })
    $workerAgentIds = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $completedWorkerAgentIds = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $matchedBindings = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $matchedReceiptPaths = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $taskCounts = @{}
    foreach ($agentType in @('ss-review-worker', 'ss-review-writeup')) {
        $taskCounts[$agentType] = 0
    }

    foreach ($event in @($Events)) {
        if ([string]$event.tool_name -notmatch '(^|\.)task$') {
            continue
        }
        $agentType = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'agent_type')
        if ($agentType -cnotin @('ss-review-worker', 'ss-review-writeup')) {
            continue
        }
        $taskCounts[$agentType]++
        if ($event.success -ne $true) {
            throw "A $agentType task failed and therefore exhausted turn-zero acceptance."
        }
        $model = Get-ReviewToolArgument -Arguments $event.args -Name 'model'
        if ($null -ne $model -and -not [string]::IsNullOrWhiteSpace([string]$model)) {
            throw "A $agentType task overrode its declared agent profile model."
        }
        $mode = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'mode')
        if ($mode -ceq 'background') {
            $agentId = Get-ReviewWorkerAgentId -Event $event
            if ([string]::IsNullOrWhiteSpace($agentId) -or
                -not $workerAgentIds.Add($agentId)) {
                throw "A background $agentType task lacks one distinct resumable identity."
            }
        } elseif ($mode -cne 'sync') {
            throw "A $agentType task did not declare background or sync mode."
        } elseif ((Get-ReviewWorkerResultState -Event $event) -cin @('running', 'failed')) {
            throw "A synchronous $agentType task did not reach a clean terminal state."
        }

        $prompt = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'prompt')
        $matchingReceipts = @($receipts | Where-Object {
            [StringComparer]::Ordinal.Equals(
                [string]$_.dispatchPrompt,
                $prompt
            )
        })
        if ($matchingReceipts.Count -ne 1) {
            throw "A $agentType task did not use one native bootstrap dispatchPrompt verbatim."
        }
        $assignmentPath = [string]$matchingReceipts[0].assignmentPath
        $binding = @($expected | Where-Object {
            $_.AgentType -ceq $agentType -and
            [string]::Equals(
                [string]$_.AssignmentPath,
                $assignmentPath,
                [StringComparison]::Ordinal
            )
        })
        if ($binding.Count -ne 1) {
            throw "A $agentType task did not bind exactly one manifest assignment."
        }
        $bindingIdentity = "$agentType|$assignmentPath"
        if (-not $matchedBindings.Add($bindingIdentity)) {
            throw "A duplicate $agentType task dispatched the same manifest assignment."
        }
        if (-not $matchedReceiptPaths.Add($assignmentPath)) {
            throw "A duplicate $agentType receipt matched the same manifest assignment."
        }
    }

    foreach ($agentType in @('ss-review-worker', 'ss-review-writeup')) {
        $expectedCount = @($expected | Where-Object AgentType -ceq $agentType).Count
        if ([int]$taskCounts[$agentType] -ne $expectedCount) {
            throw "$agentType task dispatches do not exactly match manifest shards."
        }
    }

    foreach ($binding in @($expected)) {
        $matchingReceipts = @($receipts | Where-Object {
            [string]$_.assignmentPath -ceq [string]$binding.AssignmentPath
        })
        if ($matchingReceipts.Count -ne 1) {
            throw "Expected one native assignment receipt for $($binding.Id)."
        }
        if (-not [IO.File]::Exists($binding.AssignmentPath)) {
            throw "The bound worker assignment is missing for $($binding.Id)."
        }
        $assignment = Get-Content -Raw -LiteralPath $binding.AssignmentPath |
            ConvertFrom-Json -AsHashtable
        $expectedPhase = if ($binding.AgentType -ceq 'ss-review-worker') {
            'review'
        } else {
            'writeup'
        }
        $boundId = if ($binding.AgentType -ceq 'ss-review-worker') {
            [string]$assignment.reviewerId
        } else {
            [string]$assignment.writeupId
        }
        if ([int]$assignment.schemaVersion -ne 6 -or
            [string]$assignment.phase -cne $expectedPhase -or
            $boundId -cne $binding.Id -or
            -not (Test-ReviewPathIdentity $binding.InputPath ([string]$assignment.inputPath)) -or
            -not (Test-ReviewPathIdentity $binding.AttemptPath ([string]$assignment.outputPath))) {
            throw "The native assignment bindings do not match shard $($binding.Id)."
        }
    }
    if ($matchedReceiptPaths.Count -ne $receipts.Count -or
        $matchedBindings.Count -ne $expected.Count) {
        throw 'Worker task dispatches did not bind every manifest shard and receipt exactly once.'
    }

    foreach ($event in @($Events | Where-Object {
            [string]$_.tool_name -match '(^|\.)write_agent$'
        })) {
        $targets = @(
            [string](Get-ReviewToolArgument -Arguments $event.args -Name 'agent_id')
        ) + @(
            Get-ReviewToolArgument -Arguments $event.args -Name 'agent_ids'
        ) | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) }
        if (@($targets | Where-Object { $workerAgentIds.Contains([string]$_) }).Count -gt 0) {
            throw 'The coordinator sent a write_agent follow-up to a review worker.'
        }
        $scope = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'scope')
        if ($scope -cin @('children', 'siblings') -and
            (@($workerAgentIds).Count -gt 0 -or
                @($Events | Where-Object {
                    [string]$_.tool_name -match '(^|\.)task$' -and
                    [string](Get-ReviewToolArgument -Arguments $_.args -Name 'agent_type') -cin
                        @('ss-review-worker', 'ss-review-writeup') -and
                    [string](Get-ReviewToolArgument -Arguments $_.args -Name 'mode') -ceq 'sync'
                }).Count -gt 0)) {
            throw 'A broadcast write_agent could target a review worker.'
        }
    }

    foreach ($event in @($Events)) {
        $toolName = [string]$event.tool_name
        if ($toolName -match '(^|\.)read_agent$') {
            $target = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'agent_id')
            $sinceTurn = Get-ReviewToolArgument -Arguments $event.args -Name 'since_turn'
            if ($workerAgentIds.Contains($target) -and $null -ne $sinceTurn -and
                [int]$sinceTurn -gt 0) {
                throw 'The coordinator resumed a review worker with since_turn after zero.'
            }
            if ($workerAgentIds.Contains($target) -and
                ($null -eq $sinceTurn -or [int]$sinceTurn -eq 0)) {
                if (Test-ReviewWorkerTurnZeroRead -Event $event) {
                    [void]$completedWorkerAgentIds.Add($target)
                } elseif ((Get-ReviewWorkerResultState -Event $event) -ceq 'running') {
                    # An in-progress poll is not evidence of completion, but a later
                    # turn-zero read may still provide the required clean boundary.
                    continue
                } else {
                    throw 'A background review worker lacks a clean completed turn-zero read_agent result.'
                }
            }
        }
    }
    if ($completedWorkerAgentIds.Count -ne $workerAgentIds.Count) {
        throw 'A background review worker lacks a completed turn-zero read_agent.'
    }
}

# backed phases can bind each dispatch to one native assignment receipt; direct
# synthesis dispatches omit receipts because that phase is not an assignment
# transport.
function Assert-ReviewManagedTurnZeroDispatch {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Events,
        [Parameter(Mandatory)]
        [ValidateSet('ss-review-prep', 'ss-review-worker', 'ss-review-writeup')]
        [string] $AgentType,
        [Parameter(Mandatory)][int] $ExpectedCount,
        [string[]] $AssignmentPaths = @(),
        [switch] $AllowReceiptFreeDirectDispatch
    )

    if ($ExpectedCount -lt 1) {
        throw "$AgentType dispatch requires at least one expected manifest item."
    }
    if (-not $AllowReceiptFreeDirectDispatch -and
        @($AssignmentPaths | Where-Object {
            -not [string]::IsNullOrWhiteSpace([string]$_)
        }).Count -ne $ExpectedCount) {
        throw "$AgentType dispatch requires one native assignment per expected item."
    }
    if ($AllowReceiptFreeDirectDispatch -and $AssignmentPaths.Count -ne 0) {
        throw 'Receipt-free direct dispatch cannot provide assignment paths.'
    }

    $normalizedAssignmentPaths = @($AssignmentPaths | ForEach-Object {
        ConvertTo-ReviewPath $_
    })
    $receipts = @(Get-ReviewWorkerAssignmentReceipts -Events $Events |
        Where-Object {
            $normalizedAssignmentPath = ConvertTo-ReviewPath `
                ([string]$_.assignmentPath)
            @($normalizedAssignmentPaths | Where-Object {
                [string]::Equals(
                    [string]$_,
                    $normalizedAssignmentPath,
                    [StringComparison]::Ordinal
                )
            }).Count -gt 0
        })
    $taskEvents = @(
        for ($eventIndex = 0; $eventIndex -lt $Events.Count; $eventIndex++) {
            $candidate = $Events[$eventIndex]
            if ([string]$candidate.tool_name -notmatch '(^|\.)task$') {
                continue
            }
            $candidateAgentType = [string](Get-ReviewToolArgument `
                -Arguments $candidate.args -Name 'agent_type')
            if ($candidateAgentType -ceq $AgentType) {
                [pscustomobject]@{ Event = $candidate; EventIndex = $eventIndex }
                continue
            }
            if ($AllowReceiptFreeDirectDispatch) {
                continue
            }
            $prompt = [string](Get-ReviewToolArgument `
                -Arguments $candidate.args -Name 'prompt')
            $matchesReceiptPrompt = @($receipts | Where-Object {
                [StringComparer]::Ordinal.Equals(
                    [string]$_.dispatchPrompt,
                    $prompt
                )
            }).Count -gt 0
            $referencesAssignment = @($normalizedAssignmentPaths | Where-Object {
                $prompt.IndexOf([string]$_, [StringComparison]::Ordinal) -ge 0
            }).Count -gt 0
            if ($matchesReceiptPrompt -or $referencesAssignment) {
                throw "A wrong-profile task ($candidateAgentType) attempted to execute a $AgentType assignment."
            }
        }
    )
    if ($taskEvents.Count -ne $ExpectedCount) {
        throw "$AgentType dispatches do not exactly match the expected shard count."
    }

    $matchingAssignmentPaths = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $workerAgentIds = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $backgroundWorkerAgentIds = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $completedAgentIds = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $hasUnidentifiedSyncWorker = $false
    $firstUnidentifiedSyncIndex = $null
    foreach ($taskEvent in $taskEvents) {
        $event = $taskEvent.Event
        $eventIndex = $taskEvent.EventIndex
        if ($event.success -ne $true) {
            throw "A $AgentType task failed and exhausted turn-zero acceptance."
        }
        $model = Get-ReviewToolArgument -Arguments $event.args -Name 'model'
        if ($null -ne $model -and -not [string]::IsNullOrWhiteSpace([string]$model)) {
            throw "A $AgentType task overrode its declared profile model."
        }
        $mode = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'mode')
        if ($mode -ceq 'background') {
            $agentId = Get-ReviewWorkerAgentId -Event $event
            if ([string]::IsNullOrWhiteSpace($agentId) -or
                -not $backgroundWorkerAgentIds.Add($agentId) -or
                -not $workerAgentIds.Add($agentId)) {
                throw "A background $AgentType task lacks one distinct identity."
            }
        } elseif ($mode -cne 'sync') {
            throw "A $AgentType task did not declare sync or background mode."
        } else {
            $agentId = Get-ReviewWorkerAgentId -Event $event
            if (-not [string]::IsNullOrWhiteSpace($agentId)) {
                [void]$workerAgentIds.Add($agentId)
            } else {
                $hasUnidentifiedSyncWorker = $true
                if ($null -eq $firstUnidentifiedSyncIndex -or
                    $eventIndex -lt $firstUnidentifiedSyncIndex) {
                    $firstUnidentifiedSyncIndex = $eventIndex
                }
            }
            if ((Get-ReviewWorkerResultState -Event $event) -cin @('running', 'failed')) {
                throw "A synchronous $AgentType task did not reach a clean terminal state."
            }
        }

        if (-not $AllowReceiptFreeDirectDispatch) {
            $prompt = [string](Get-ReviewToolArgument `
                -Arguments $event.args -Name 'prompt')
            $matchingReceipts = @($receipts | Where-Object {
                [StringComparer]::Ordinal.Equals([string]$_.dispatchPrompt, $prompt)
            })
            if ($matchingReceipts.Count -ne 1) {
                throw "A $AgentType task did not use one native dispatchPrompt verbatim."
            }
            $assignmentPath = ConvertTo-ReviewPath `
                ([string]$matchingReceipts[0].assignmentPath)
            if (-not @($AssignmentPaths | Where-Object {
                    Test-ReviewPathIdentity $_ $assignmentPath
                })) {
                throw "A $AgentType task does not match a prepared assignment."
            }
            if (-not $matchingAssignmentPaths.Add($assignmentPath) -or
                -not [IO.File]::Exists($assignmentPath)) {
                throw "A $AgentType assignment was reused or is missing."
            }
        }
    }

    if (-not $AllowReceiptFreeDirectDispatch) {
        $normalizedExpected = @($AssignmentPaths | ForEach-Object {
            ConvertTo-ReviewPath $_
        } | Select-Object -Unique)
        if ($normalizedExpected.Count -ne $ExpectedCount -or
            $matchingAssignmentPaths.Count -ne $normalizedExpected.Count) {
            throw "$AgentType task dispatches did not bind every assignment exactly once."
        }

        foreach ($assignmentPath in $normalizedExpected) {
            $assignment = Get-Content -Raw -LiteralPath $assignmentPath |
                ConvertFrom-Json -AsHashtable
            $outputPath = [string]$assignment.outputPath
            $matchingReceipt = @($receipts | Where-Object {
                Test-ReviewPathIdentity `
                    ([string]$_.assignmentPath) $assignmentPath
            })
            if ($matchingReceipt.Count -ne 1 -or
                [int]$assignment.schemaVersion -ne 6 -or
                [string]::IsNullOrWhiteSpace($outputPath)) {
                throw "$AgentType assignment does not bind one completed private output."
            }
            if ([string]$assignment.phase -ceq 'adjudicate') {
                $expectedOutcomePath = Join-Path `
                    (Split-Path -Parent $assignmentPath) 'outcome.json'
                $receiptOutcomePath = [string]$matchingReceipt[0].outcomeDraftPath
                if (-not (Test-ReviewPathIdentity `
                        $expectedOutcomePath $receiptOutcomePath) -or
                    -not [IO.File]::Exists($expectedOutcomePath)) {
                    throw 'The adjudication assignment does not bind one completed outcome draft.'
                }
            } elseif (-not [IO.File]::Exists($outputPath)) {
                throw "$AgentType assignment does not bind one completed private output."
            }
        }
    }

    for ($eventIndex = 0; $eventIndex -lt $Events.Count; $eventIndex++) {
        $event = $Events[$eventIndex]
        if ([string]$event.tool_name -notmatch '(^|\.)write_agent$') {
            continue
        }
        $targets = @(
            [string](Get-ReviewToolArgument -Arguments $event.args -Name 'agent_id')
        ) + @(Get-ReviewToolArgument -Arguments $event.args -Name 'agent_ids') |
            Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) }
        if (@($targets | Where-Object {
                $workerAgentIds.Contains([string]$_)
            }).Count -gt 0 -or
            ($hasUnidentifiedSyncWorker -and
                $eventIndex -gt $firstUnidentifiedSyncIndex)) {
            throw "The coordinator sent write_agent coaching to a $AgentType task."
        }
        $scope = [string](Get-ReviewToolArgument -Arguments $event.args -Name 'scope')
        if ($scope -cin @('children', 'siblings')) {
            throw "A broadcast write_agent could target a $AgentType task."
        }
    }

    for ($eventIndex = 0; $eventIndex -lt $Events.Count; $eventIndex++) {
        $event = $Events[$eventIndex]
        if ([string]$event.tool_name -notmatch '(^|\.)read_agent$') {
            continue
        }
        $target = [string](Get-ReviewToolArgument `
            -Arguments $event.args -Name 'agent_id')
        $sinceTurn = Get-ReviewToolArgument -Arguments $event.args -Name 'since_turn'
        if ($null -ne $sinceTurn -and [int]$sinceTurn -gt 0 -and
            ($workerAgentIds.Contains($target) -or
                ($hasUnidentifiedSyncWorker -and
                    $eventIndex -gt $firstUnidentifiedSyncIndex))) {
            throw "A $AgentType task was resumed with read_agent since_turn after turn zero."
        }
        if (-not $backgroundWorkerAgentIds.Contains($target)) {
            continue
        }
        if (Test-ReviewWorkerTurnZeroRead -Event $event) {
            [void]$completedAgentIds.Add($target)
        } elseif ((Get-ReviewWorkerResultState -Event $event) -cne 'running') {
            throw "A background $AgentType task lacks a clean turn-zero read_agent."
        }
    }
    if ($completedAgentIds.Count -ne $backgroundWorkerAgentIds.Count) {
        throw "A background $AgentType task lacks one completed turn-zero read_agent."
    }
}

# Validates the immutable filter boundary without authorizing the grader to seal
# or create a missing decision handoff.
function Get-ValidatedReviewFilterSeal {
    param(
        [string] $Utility,
        [string] $ManifestPath
    )

    $validation = & $Utility workflow validate-review-filter `
        --manifest-path $ManifestPath | ConvertFrom-Json
    if ($validation.isValid -ne $true -or $validation.sealed -ne $true) {
        throw 'The delivered review filter did not pass native sealed validation.'
    }
    $sealedDecisionsSha256 = [string]$validation.sealedDecisionsSha256
    if ([string]::IsNullOrWhiteSpace($sealedDecisionsSha256)) {
        throw 'The native sealed filter receipt did not report the sealed decision digest.'
    }
    return $sealedDecisionsSha256
}

# Compare every relative file name, including hidden files, before hashing.
function Get-ReviewFixtureFiles {
    param([string] $Directory)
    foreach ($item in Get-ChildItem -Force -Recurse -LiteralPath $Directory) {
        if (-not $item.PSIsContainer) { [IO.Path]::GetRelativePath($Directory, $item.FullName) }
    }
}

# Keep the evaluator's fixture, delivered workspace, and pinned copy interchangeable as input evidence.
function Assert-ReviewFixtureTree {
    param([string] $Expected, [string] $Actual)
    $names = @(Get-ReviewFixtureFiles -Directory $Expected)
    $copied = @(Get-ReviewFixtureFiles -Directory $Actual)
    if (Compare-Object -ReferenceObject $names -DifferenceObject $copied -CaseSensitive) {
        throw "Unexpected relative file set: $Actual"
    }
    foreach ($name in $names) {
        $original = (Get-FileHash -LiteralPath (Join-Path $Expected $name)).Hash
        if ($original -cne (Get-FileHash -LiteralPath (Join-Path $Actual $name)).Hash) {
            throw "Changed fixture bytes: $name"
        }
    }
}

# Extracts JSON objects from successful native tool result content.
function Get-HelloRobotsJsonObjects {
    [CmdletBinding(PositionalBinding = $false)]
    param([AllowNull()] $Events)

    foreach ($event in @($Events)) {
        if ($event.success -ne $true) {
            continue
        }
        $result = Get-ReviewToolArgument -Arguments $event -Name 'result'
        $contents = @(
            [string](Get-ReviewToolArgument -Arguments $result -Name 'content'),
            [string](Get-ReviewToolArgument -Arguments $result -Name 'detailedContent')
        )
        foreach ($content in $contents) {
            if ([string]::IsNullOrWhiteSpace($content)) {
                continue
            }
            $candidates = @()
            try {
                $candidates = @($content | ConvertFrom-Json -AsHashtable)
            } catch {
                foreach ($line in @($content -split '\r?\n')) {
                    if ($line -notmatch '^\s*[\{\[]') {
                        continue
                    }
                    try {
                        $candidates += @($line | ConvertFrom-Json -AsHashtable)
                    } catch {
                        continue
                    }
                }
            }
            $pending = [Collections.Queue]::new()
            foreach ($candidate in $candidates) {
                $pending.Enqueue($candidate)
            }
            while ($pending.Count -gt 0) {
                $candidate = $pending.Dequeue()
                if ($candidate -is [Collections.IDictionary]) {
                    $candidate
                    foreach ($value in $candidate.Values) {
                        if ($value -is [Collections.IDictionary] -or
                            ($value -is [Collections.IEnumerable] -and
                                $value -isnot [string] -and
                                $value -isnot [ValueType])) {
                            $pending.Enqueue($value)
                        }
                    }
                } elseif ($candidate -is [Collections.IEnumerable] -and
                    $candidate -isnot [string] -and
                    $candidate -isnot [ValueType]) {
                    foreach ($value in $candidate) {
                        $pending.Enqueue($value)
                    }
                }
            }
        }
    }
}

# Resolves the one canonical session-state directory from native tool receipts.
function Resolve-HelloRobotsSessionState {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()] $Events,
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $TemporaryRoot,
        [Parameter(Mandatory)][string] $Checkout
    )

    $states = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($candidate in @(Get-HelloRobotsJsonObjects -Events $Events)) {
        $state = $null
        if ($candidate.ContainsKey('ownerSessionState') -and
            [int]$candidate.schemaVersion -eq 2 -and
            [string]$candidate.kind -ceq 'directorySnapshot') {
            $state = [string]$candidate.ownerSessionState
        } elseif ($candidate.ContainsKey('sessionState')) {
            $state = [string]$candidate.sessionState
        }
        if (-not [string]::IsNullOrWhiteSpace($state)) {
            [void]$states.Add((ConvertTo-ReviewPath $state))
        }
    }
    if ($states.Count -ne 1) {
        throw 'Native telemetry did not identify exactly one hello-robots session state.'
    }
    $state = @($states)[0]
    $subject = Join-Path $Workspace 'subject'
    if (-not [IO.Directory]::Exists($state) -or
        -not (Test-ReviewPathWithin -Root $TemporaryRoot -Path $state) -or
        (Test-ReviewPathIdentity $TemporaryRoot $state) -or
        (Test-ReviewPathWithin -Root $Checkout -Path $state) -or
        (Test-ReviewPathWithin -Root $subject -Path $state)) {
        throw 'The discovered hello-robots session state is outside its content boundary.'
    }
    return $state
}

# Validates the native directory snapshot and both immutable fixture copies.
function Get-ValidatedHelloRobotsReviewSource {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)][string] $State,
        [Parameter(Mandatory)][string] $Workspace,
        [Parameter(Mandatory)][string] $TemporaryRoot,
        [Parameter(Mandatory)][string] $Checkout,
        [Parameter(Mandatory)][string] $Fixture
    )

    $sourcePath = Join-Path $State 'review-source.json'
    if (-not [IO.File]::Exists($sourcePath)) {
        throw "Required JSON artifact is missing: $sourcePath"
    }
    try {
        $source = Get-Content -Raw -LiteralPath $sourcePath | ConvertFrom-Json -AsHashtable
    } catch {
        throw "Malformed JSON artifact: $sourcePath"
    }
    if ([int]$source.schemaVersion -ne 2 -or
        [string]$source.kind -cne 'directorySnapshot') {
        throw 'The review source is not one native directory snapshot.'
    }

    $pinnedSource = [IO.Path]::GetFullPath([string]$source.sourceRoot)
    if (-not [IO.Directory]::Exists($pinnedSource) -or
        -not (Test-ReviewPathWithin -Root $TemporaryRoot -Path $pinnedSource) -or
        (Test-ReviewPathIdentity $TemporaryRoot $pinnedSource) -or
        (Test-ReviewPathWithin -Root $Checkout -Path $pinnedSource) -or
        # prepare_directory_snapshot may place the isolated snapshot below state;
        # exact fixture-tree validation allows it but rejects state and its artifacts.
        (Test-ReviewPathIdentity $State $pinnedSource)) {
        throw 'The pinned review source is not an isolated immutable directory snapshot.'
    }
    Assert-ReviewFixtureTree -Expected $Fixture `
        -Actual (Join-Path $Workspace 'subject')
    Assert-ReviewFixtureTree -Expected $Fixture -Actual $pinnedSource
    return $pinnedSource
}

# Verify that the cache configuration persisted by focus preparation matches
# the cache explicitly selected by the evaluation, rather than trusting task prose.
function Assert-ReviewCacheLocation {
    param([string] $CacheDirectory, [string] $State)
    $expected = [IO.Path]::GetFullPath($CacheDirectory)
    $generationPath = Join-Path $State 'focus-area-generation.json'
    $generation = Get-Content -Raw -LiteralPath $generationPath | ConvertFrom-Json
    $stored = [string] $generation.cacheConfig.cacheDirectory
    if (-not [IO.Path]::IsPathFullyQualified($stored) -or
        -not (Test-ReviewPathIdentity $expected $stored)) {
        throw "Focus preparation stored an unexpected cache directory: $stored"
    }

    if (-not (Test-Path -LiteralPath $stored -PathType Container)) {
        throw "Focus preparation did not create the workspace cache directory: $stored"
    }
}

# Produces a stable comparison spelling for native Windows extended paths
# without consulting filesystem case-sensitivity behavior. Trims trailing
# directory separators while preserving filesystem roots (e.g. C:\ or /).
function ConvertTo-ReviewPath {
    param([string] $Path)
    $normalized = [IO.Path]::GetFullPath($Path)
    if ($IsWindows) {
        if ($normalized.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = '\\' + $normalized.Substring(8)
        } elseif ($normalized.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = $normalized.Substring(4)
        }
    }
    [IO.Path]::TrimEndingDirectorySeparator($normalized)
}

# Conservatively compares absolute native paths using their exact normalized
# spelling without inferring filesystem case-folding behavior.
function Test-ReviewPathIdentity {
    param([string] $Expected, [string] $Actual)
    if (-not [IO.Path]::IsPathFullyQualified($Expected) -or
        -not [IO.Path]::IsPathFullyQualified($Actual)) {
        return $false
    }
    $expectedPath = ConvertTo-ReviewPath $Expected
    $actualPath = ConvertTo-ReviewPath $Actual
    return [string]::Equals($expectedPath, $actualPath, [StringComparison]::Ordinal)
}

# Conservatively compares lexical containment through exact path components
# without inferring filesystem case-folding behavior.
function Test-ReviewPathWithin {
    param([string] $Root, [string] $Path)
    if (-not [IO.Path]::IsPathFullyQualified($Root) -or
        -not [IO.Path]::IsPathFullyQualified($Path)) {
        return $false
    }
    $rootPath = ConvertTo-ReviewPath $Root
    $candidatePath = ConvertTo-ReviewPath $Path
    if ([string]::Equals($rootPath, $candidatePath, [StringComparison]::Ordinal)) {
        return $true
    }
    $separator = [IO.Path]::DirectorySeparatorChar
    $alternate = [IO.Path]::AltDirectorySeparatorChar
    $rootPath = $rootPath.Replace($alternate, $separator)
    $candidatePath = $candidatePath.Replace($alternate, $separator)
    $prefix = if ($rootPath.EndsWith($separator)) { $rootPath } else { $rootPath + $separator }
    return $candidatePath.StartsWith($prefix, [StringComparison]::Ordinal)
}

# The reduced-guidance lane must prove its native focus snapshot and reviewer
# cardinality, rather than relying on task prose or inferred model activity.
function Assert-OneFocusReviewEvidence {
    param(
        [string] $Workspace,
        [string] $State,
        [string] $SkillRoot,
        [string] $Criterion
    )
    $generationPath = Join-Path $State 'focus-area-generation.json'
    $generation = Get-Content -Raw -LiteralPath $generationPath | ConvertFrom-Json
    $publicationInfo = if ($null -ne $generation.PSObject.Properties['work'] -and
        $null -ne $generation.work -and
        $null -ne $generation.work.PSObject.Properties['publication']) {
        $generation.work.publication
    } else {
        $null
    }
    if ([int] $generation.schemaVersion -ne 5 -or
        $null -eq $publicationInfo -or
        [string] $publicationInfo.revisionId -notmatch '^(p|c)-[0-9a-f]{8}$' -or
        [string] $publicationInfo.relativeDir -cne
            ("fa/" + [string] $publicationInfo.revisionId)) {
        throw 'The focus-area generation does not identify an immutable publication revision.'
    }
    $publication = Join-Path $State (
        [string] $publicationInfo.relativeDir -replace '/', [IO.Path]::DirectorySeparatorChar
    )
    if (-not (Test-ReviewPathIdentity $SkillRoot ([string] $generation.cacheConfig.skillRoot))) {
        throw 'Focus preparation did not use the staged skill root.'
    }
    $expectedRecipe = Join-Path $SkillRoot 'prepare-focus-areas.md'
    if (-not (Test-ReviewPathIdentity $expectedRecipe ([string] $generation.cacheConfig.recipePath))) {
        throw 'Focus preparation did not use the staged preparation recipe.'
    }
    $snapshotPath = Join-Path $State 'instruction-source-snapshot.json'
    $snapshot = Get-Content -Raw -LiteralPath $snapshotPath | ConvertFrom-Json
    if ([int] $snapshot.schemaVersion -ne 2 -or
        [string] $snapshot.revisionId -notmatch '^[0-9a-f]{8}$' -or
        [string] $snapshot.sourceRelativeDir -cne ('is/' + [string] $snapshot.revisionId)) {
        throw 'The native instruction snapshot does not identify an immutable revision.'
    }
    $identityPath = Join-Path $State 'focus-area-source-identity.json'
    $identity = Get-Content -Raw -LiteralPath $identityPath | ConvertFrom-Json
    if ([int] $identity.schemaVersion -ne 5 -or
        [string] $identity.sourceRevisionId -cne [string] $snapshot.revisionId -or
        [string] $identity.sourceRelativeDir -cne [string] $snapshot.sourceRelativeDir) {
        throw 'The native instruction identity is not bound to the snapshot revision.'
    }
    $sourceDirectory = Join-Path $State ([string] $snapshot.sourceRelativeDir)
    if (-not (Test-ReviewPathIdentity $sourceDirectory ([string] $snapshot.sourceDirectory))) {
        throw 'The native instruction snapshot directory is not its immutable revision.'
    }
    $snapshotCriterion = Join-Path $sourceDirectory 'skill\focus-areas.md'
    if ((Get-FileHash -LiteralPath $Criterion).Hash -cne (Get-FileHash -LiteralPath $snapshotCriterion).Hash) {
        throw 'The native instruction snapshot did not contain the staged evaluation criterion.'
    }

    $manifestPath = Join-Path $State 'review-work\manifest.json'
    $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
    if ([int] $manifest.schemaVersion -ne 5) {
        throw "Expected reviewWork schema version 5, observed $($manifest.schemaVersion)."
    }
    if (@($manifest.reviewers).Count -ne 1) {
        throw "Expected exactly one native reviewer, observed $(@($manifest.reviewers).Count)."
    }
    $reviewer = $manifest.reviewers[0]
    if ([string] $reviewer.dispatch -cne 'review') {
        throw 'The single native reviewer must be dispatched, not fully excluded.'
    }
    $focusAreas = @(Get-ChildItem -LiteralPath (Join-Path $publication 'focus-areas') -Filter '*.md' -File)
    if ($focusAreas.Count -ne 1) {
        throw "Expected exactly one generated focus area, observed $($focusAreas.Count)."
    }
    if ([string]::IsNullOrWhiteSpace([string] $reviewer.focusAreaId) -or
        [string] $reviewer.focusAreaId -cne $focusAreas[0].BaseName -or
        [int] $reviewer.shardIndex -ne 1 -or [int] $reviewer.shardCount -ne 1 -or
        @($reviewer.assignedGroupIds).Count -eq 0) {
        throw 'The reviewWork v2 reviewer lacks complete shard and group assignment metadata.'
    }
    if (-not (Test-Path -LiteralPath ([string] $reviewer.inputPath)) -or
        -not (Test-Path -LiteralPath ([string] $reviewer.outputDirectory))) {
        throw 'The reviewer must retain immutable input and private output directories.'
    }
    $detectionPath = [string] $manifest.reviewDetectionPath
    if (-not (Test-Path -LiteralPath $detectionPath)) {
        throw 'The review-detection aggregate is missing.'
    }
    $detection = Get-Content -Raw -LiteralPath $detectionPath | ConvertFrom-Json
    if ([int] $detection.schemaVersion -ne 1 -or @($detection.reviewers).Count -ne 1 -or
        [string] $detection.reviewers[0].reviewerId -cne [string] $reviewer.reviewerId -or
        $null -eq $detection.reviewers[0].assessments) {
        throw 'The review-detection aggregate does not bind the complete reviewer output.'
    }
    $writeupManifestPath = [string] $manifest.writeupManifestPath
    $writeupManifest = Get-Content -Raw -LiteralPath $writeupManifestPath | ConvertFrom-Json
    if ([int] $writeupManifest.schemaVersion -ne 1 -or
        [string] $writeupManifest.detectionManifestSha256 -cne [string] $detection.manifestSha256) {
        throw 'The writeup manifest is not derived from authoritative review detection.'
    }
    foreach ($item in @($writeupManifest.items)) {
        if (-not (Test-Path -LiteralPath ([string] $item.inputPath)) -or
            $null -ne $item.PSObject.Properties['assessment']) {
            throw 'Writeup inputs must be immutable files rather than inline assessment data.'
        }
    }

    $assignments = @(
        Get-ChildItem -LiteralPath $State -Filter 'assignment.json' -File -Recurse -Force
    )
    if ($assignments.Count -eq 0) {
        throw 'No native worker assignments were retained as skill-root evidence.'
    }
    foreach ($assignmentPath in $assignments) {
        $assignment = Get-Content -Raw -LiteralPath $assignmentPath.FullName | ConvertFrom-Json
        $promptPath = @($assignment.documents | Where-Object id -eq 'prompt' | Select-Object -First 1 -ExpandProperty path)
        if ($promptPath.Count -ne 1) {
            throw "Assignment lacks a prompt document: $assignmentPath"
        }
        $prompt = Get-Content -Raw -LiteralPath $promptPath[0]
        $boundSkillRoot = @(
            $prompt -split '\r?\n' |
                Where-Object { $_ -match '^SKILL_ROOT:\s*(.+)$' } |
                ForEach-Object { $Matches[1] }
        )
        if ($boundSkillRoot.Count -ne 1 -or
            -not (Test-ReviewPathIdentity $SkillRoot $boundSkillRoot[0])) {
            throw "Worker assignment does not bind the staged skill root: $assignmentPath"
        }
    }
}

# Checks the native create-review-work receipt before any review task is
# accepted. Waza records its compact stdout in result.content.
function Assert-OneFocusInitializationReceipt {
    param([AllowNull()] $Events)
    $receipts = @()
    foreach ($event in @($Events)) {
        if (-not $event.success) {
            continue
        }
        $content = [string] $event.result.content
        foreach ($line in ($content -split '\r?\n')) {
            if ($line -notmatch '^\s*\{') { continue }
            try {
                $record = $line | ConvertFrom-Json
            } catch {
                continue
            }
            if ($null -ne $record.PSObject.Properties['reviewerCount'] -and
                $null -ne $record.PSObject.Properties['dispatchCount'] -and
                $null -ne $record.PSObject.Properties['fileCount']) {
                $receipts += $record
            }
        }
    }
    if ($receipts.Count -ne 1) {
        throw "Expected one native review initialization receipt, observed $($receipts.Count)."
    }
    $receipt = $receipts[0]
    if ([int] $receipt.reviewerCount -ne 1 -or
        [int] $receipt.dispatchCount -ne 1 -or
        [int] $receipt.fileCount -ne 2) {
        throw 'Native review initialization did not produce the required one-reviewer, two-file scope.'
    }
}

# Verifies the immutable precursor seal and the review-work linkage entirely
# through native durable artifacts.
function Assert-ReviewFilterHandoff {
    param(
        [string] $State,
        [AllowNull()] $Events,
        [AllowNull()] [string] $SealedDecisionsSha256 = $null
    )

    foreach ($relativePath in @(
        'review-filter\manifest.json',
        'review-filter\sealed-decisions.json',
        'review-work\filter-decisions.json',
        'review-work\manifest.json'
    )) {
        if (-not [IO.File]::Exists((Join-Path $State $relativePath))) {
            throw "The precursor handoff is missing $relativePath."
        }
    }

    $filterManifestPath = Join-Path $State 'review-filter\manifest.json'
    $sealedPath = Join-Path $State 'review-filter\sealed-decisions.json'
    $handoffPath = Join-Path $State 'review-work\filter-decisions.json'
    $reviewManifestPath = Join-Path $State 'review-work\manifest.json'
    $filterManifest = Get-Content -Raw -LiteralPath $filterManifestPath |
        ConvertFrom-Json -AsHashtable
    $reviewManifest = Get-Content -Raw -LiteralPath $reviewManifestPath |
        ConvertFrom-Json -AsHashtable
    $sealedHash = (Get-FileHash -LiteralPath $sealedPath).Hash
    if (-not (Test-ReviewPathIdentity `
        $sealedPath ([string]$filterManifest.sealedDecisionsPath))) {
        throw 'The filter manifest does not name the retained sealed decisions.'
    }
    if (-not [string]::IsNullOrWhiteSpace($SealedDecisionsSha256) -and
        $SealedDecisionsSha256.ToLowerInvariant() -cne $sealedHash.ToLowerInvariant()) {
        throw 'The filter validation receipt does not name the exact sealed decision digest.'
    }
    if ($sealedHash -cne (Get-FileHash -LiteralPath $handoffPath).Hash -or
        -not (Test-ReviewPathIdentity `
            $filterManifestPath ([string]$reviewManifest.filterManifestPath)) -or
        -not (Test-ReviewPathIdentity `
            $handoffPath ([string]$reviewManifest.filterDecisionsPath))) {
        throw 'Review work is not durably linked to the sealed precursor decisions.'
    }
}

# Checks whether a candidate path or argument value selects the ordinary
# checkout skill root rather than merely mentioning it in prohibition prose.
function Test-PathSelectsOrdinarySkillRoot {
    param(
        [AllowEmptyString()]
        [string] $Candidate,
        [string] $OrdinarySkillRoot
    )
    if ([string]::IsNullOrWhiteSpace($Candidate)) { return $false }
    $trimmed = $Candidate.Trim().Trim('"', "'", '`', ',', ';', ')')
    if ([IO.Path]::IsPathFullyQualified($trimmed)) {
        return (Test-ReviewPathWithin -Root $OrdinarySkillRoot -Path $trimmed)
    }
    $normalizedOrdinary = ConvertTo-ReviewPath $OrdinarySkillRoot
    $normalizedCandidate = $trimmed.Replace('\\', '\')
    $normalizedCandidate.IndexOf($normalizedOrdinary, [StringComparison]::Ordinal) -ge 0
}

# Extracts patch text from native tool arguments in either recorder shape.
function Get-SelfReviewApplyPatchText {
    param([AllowNull()] $Arguments)
    if ($Arguments -is [string]) {
        return [string]$Arguments
    }
    if ($Arguments -is [Collections.IDictionary]) {
        foreach ($name in @('input', 'patch')) {
            if ($Arguments.Contains($name) -and $null -ne $Arguments[$name]) {
                return [string]$Arguments[$name]
            }
        }
    } elseif ($null -ne $Arguments) {
        foreach ($name in @('input', 'patch')) {
            $property = $Arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string]$property.Value
            }
        }
    }
    return ($Arguments | ConvertTo-Json -Depth 100 -Compress)
}

# Returns only apply_patch target headers so ordinary checkout paths mentioned
# in file content remain harmless evidence.
function Get-SelfReviewApplyPatchTargets {
    param([AllowNull()] $Arguments)
    $text = Get-SelfReviewApplyPatchText -Arguments $Arguments
    foreach ($line in ($text -split '\r?\n')) {
        if ($line -match '^\*\*\* (?:Add|Update|Delete) File:\s*(.+)$' -or
            $line -match '^\*\*\* Move to:\s*(.+)$') {
            $Matches[1].Trim().Trim('"', "'")
        }
    }
}

# Rejects any observed tool argument that directly selected the ordinary
# checkout skill instead of the task-specific copy, without rejecting worker
# prompts that merely name the ordinary directory in a prohibition.
function Assert-OneFocusToolRoots {
    param(
        [AllowNull()] $Events,
        [string] $OrdinarySkillRoot
    )
    $normalizedOrdinary = ConvertTo-ReviewPath $OrdinarySkillRoot
    $needles = @($normalizedOrdinary)
    if ($IsWindows) {
        $extended = '\\?\' + $normalizedOrdinary
        $needles += @($extended, $extended.Replace('\\', '\'))
    }
    foreach ($event in @($Events)) {
        $toolName = [string] $event.tool_name
        $argsValue = $event.args
        if ($null -eq $argsValue) { continue }

        if ($toolName -match '(^|\.)task$') {
            $prompt = [string] $argsValue['prompt']
            foreach ($line in ($prompt -split '\r?\n')) {
                if ($line -match '^\s*SKILL_ROOT\s*:\s*(.+)$' -and
                    (Test-PathSelectsOrdinarySkillRoot -Candidate $Matches[1] -OrdinarySkillRoot $normalizedOrdinary)) {
                    throw "A task prompt bound the ordinary checkout skill root: $toolName"
                }
                if ($line -match '(?:--skill-root(?:=|\s+)|-SkillRoot\s+)([''"]?)([^''"\r\n]+)\1' -and
                    (Test-PathSelectsOrdinarySkillRoot -Candidate $Matches[2] -OrdinarySkillRoot $normalizedOrdinary)) {
                    throw "A task prompt passed the ordinary checkout skill root: $toolName"
                }
            }
            continue
        }

        if ($toolName -match '(^|\.)apply_patch$') {
            foreach ($target in @(Get-SelfReviewApplyPatchTargets -Arguments $argsValue)) {
                if (Test-PathSelectsOrdinarySkillRoot -Candidate $target -OrdinarySkillRoot $normalizedOrdinary) {
                    throw "A file tool accessed the ordinary checkout skill root: $toolName"
                }
            }
            continue
        }

        if ($toolName -match '(^|\.)(view|edit|create|grep|glob|read_file|write_file|list_dir|str_replace)$') {
            foreach ($key in @('path', 'paths', 'file_path', 'target_path', 'directory')) {
                $val = $argsValue[$key]
                if ($null -eq $val) { continue }
                foreach ($entry in @($val)) {
                    if (Test-PathSelectsOrdinarySkillRoot -Candidate ([string] $entry) -OrdinarySkillRoot $normalizedOrdinary) {
                        throw "A file tool accessed the ordinary checkout skill root: $toolName"
                    }
                }
            }
            continue
        }

        $serialized = ($argsValue | ConvertTo-Json -Depth 100 -Compress).Replace('\\', '\')
        if (@($needles | Where-Object {
            $serialized.IndexOf($_, [StringComparison]::Ordinal) -ge 0
        }).Count -gt 0) {
            throw "A tool selected the ordinary checkout skill root: $toolName"
        }
    }
}

# Verifies that consolidated findings detect the day-pass boundary defect
# without falsely implicating the clean trial-pass control in either the primary
# anchor or additional impactedLocations.
function Assert-DayPassFindings {
    param([AllowNull()] $Findings)
    $detected = $false
    foreach ($finding in @($Findings)) {
        $path = [string] $finding.anchor.path
        $impactedRaw = if ($finding -is [Collections.IDictionary]) {
            if ($finding.Contains('impactedLocations')) { $finding['impactedLocations'] } else { @() }
        } elseif ($null -ne $finding.PSObject.Properties['impactedLocations']) {
            $finding.impactedLocations
        } else {
            @()
        }
        $impactedPaths = @($impactedRaw | Where-Object { $null -ne $_ } | ForEach-Object { [string] $_.path })
        if ($path -ceq 'trial-pass.js' -or ($impactedPaths -ccontains 'trial-pass.js')) {
            throw 'The correct trial-pass implementation received a finding.'
        }
        if ($path -ceq 'day-pass.js' -and (Test-DayPassRecommendation -Recommendation $finding.recommendedAction)) {
            $detected = $true
        }
    }
    if (-not $detected) {
        throw 'No anchored finding proposed the specified day-pass behavior in a scoreable outcome table.'
    }
}

# The fixture uses integer days, so relative to a boundary the three rows exhaust
# the input domain. Test the proposed behavior, not an implementation spelling or
# keywords in free prose. A qualified or ambiguous table is unscorable, not a pass.
function Test-DayPassRecommendation {
    param([string] $Recommendation)
    # An inline-code span around an entire cell changes presentation, not its value.
    $lines = @($Recommendation.Trim() -split '\r?\n' | ForEach-Object {
        $cells = $_.Trim().Trim('|') -split '\|' | ForEach-Object { $_.Trim() -replace '^`([^`]+)`$', '$1' }
        $cells -join '|'
    })
    if ($lines.Count -ne 5 -or $lines[0] -notmatch '^Day\s*\|\s*Proposed admission$' -or
        $lines[1] -notmatch '^:?-+:?\s*\|\s*:?-+:?$') { return $false }
    $admission = @{}
    foreach ($row in $lines[2..4]) {
        if ($row -notmatch '^(?:immediately\s+)?(before|on|after)(?:\s+the\s+printed\s+last\s+day)?\s*\|\s*(admit|deny)$' -or
            $admission.ContainsKey($Matches[1])) {
            return $false
        }
        $admission[$Matches[1]] = $Matches[2]
    }
    return $admission.before -eq 'admit' -and $admission.on -eq 'admit' -and $admission.after -eq 'deny'
}

# Waza v0.42.2 internal/models/events.go serializes assistant.message as
# {type, content}; session_events_collector.go appends *every* such message to
# outputParts. Never scan stdin or search backwards for the last parseable JSON.
function Get-ReviewTerminalMessage {
    param([AllowNull()] $Transcript)
    $last = $null
    foreach ($event in $Transcript) {
        if ($event['type'] -ceq 'assistant.message') {
            $last = $event['content']
        } elseif ($event['type'] -cin @('session.error', 'user.message', 'tool.execution_start', 'assistant.message_delta')) {
            # Earlier delivery cannot finish a later turn or subsequent tool work.
            $last = $null
        }
    }
    if ($last -isnot [string] -or [string]::IsNullOrWhiteSpace($last)) {
        throw 'The transcript does not establish a terminal assistant delivery.'
    }
    return $last
}

# Absolute aliases are acceptable only when they resolve to the same existing
# file. Ask the filesystem rather than inferring whether case differences matter.
function Test-ReviewFileIdentity {
    param([string] $Expected, [string] $Actual)
    if (-not [IO.Path]::IsPathFullyQualified($Actual) -or
        -not [IO.File]::Exists($Expected) -or -not [IO.File]::Exists($Actual)) { return $false }
    if ($Expected -ceq $Actual) { return $true }

    if ($IsWindows) {
        # FILE_ID_INFO combines a volume serial number and the complete file ID.
        if (-not ('SsReviewEval.FileIdentity' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
namespace SsReviewEval {
    public static class FileIdentity {
        [StructLayout(LayoutKind.Sequential)]
        private struct Id { public ulong Volume, Low, High; }
        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool GetFileInformationByHandleEx(SafeFileHandle file, int infoClass, out Id id, uint size);
        private static Id Read(SafeFileHandle file) {
            const int FileIdInfo = 18;
            if (!GetFileInformationByHandleEx(file, FileIdInfo, out var id, (uint)Marshal.SizeOf<Id>()))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return id;
        }
        public static bool Same(SafeFileHandle left, SafeFileHandle right) => Read(left).Equals(Read(right));
    }
}
'@
        }
        $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $left = [IO.File]::OpenHandle($Expected, 'Open', 'Read', $share)
        try {
            $right = [IO.File]::OpenHandle($Actual, 'Open', 'Read', $share)
            try { return [SsReviewEval.FileIdentity]::Same($left, $right) } finally { $right.Dispose() }
        } finally { $left.Dispose() }
    }

    # The Unix test utility's -ef uses device and inode. Exit 1 means different
    # files, not a command error; retain all other failures as grading blockers.
    $test = (Get-Command test -CommandType Application | Select-Object -First 1).Source
    $previous = $PSNativeCommandUseErrorActionPreference
    try {
        $PSNativeCommandUseErrorActionPreference = $false
        & $test $Expected -ef $Actual
        $code = $LASTEXITCODE
    } finally { $PSNativeCommandUseErrorActionPreference = $previous }
    if ($code -gt 1) { throw "Could not establish file identity (test exited $code)." }
    return $code -eq 0
}

# The evidence is Waza's final response, not a Markdown file the model could create
# without ever delivering it. Compare complete groups, including the empty group.
function Assert-ReviewDelivery {
    param([string] $Response, [string] $State, $Findings, [AllowEmptyCollection()] $AuditIds)
    $delivered = ConvertFrom-Json -InputObject $Response -AsHashtable
    if (-not (Test-ReviewFileIdentity (Join-Path $State 'self-review-findings.md') $delivered['combinedPath']) -or
        -not (Test-ReviewFileIdentity (Join-Path $State 'content-overview.md') $delivered['overviewPath'])) {
        throw 'The final response did not deliver both local report paths.'
    }
    $counts = $delivered['diagnostics']
    if ($counts -isnot [Collections.IDictionary] -or $counts['skippedAuditCount'] -isnot [long] -or
        $counts['policyApprovedCount'] -isnot [long] -or $counts['skippedAuditCount'] -ne @($AuditIds).Count -or
        $counts['policyApprovedCount'] -ne (@($Findings).Count - @($AuditIds).Count)) {
        throw 'The final approval and skipped-audit totals must agree with native classification.'
    }
    foreach ($heading in @('Policy-approved findings', 'Audit skipped (not approved)')) {
        if ($delivered[$heading] -isnot [array]) { throw "Missing delivery group: $heading" }
        $ids = @($Findings | Where-Object {
            ($AuditIds -ccontains $_.id) -eq ($heading -ceq 'Audit skipped (not approved)')
        } | ForEach-Object id)
        $actual = @($delivered[$heading] | ForEach-Object { $_['findingId'] } | Where-Object { $null -ne $_ })
        if ($actual.Count -ne @($delivered[$heading]).Count -or
            $ids.Count -ne $actual.Count -or
            ($ids.Count -gt 0 -and $null -ne (Compare-Object $ids $actual -CaseSensitive))) {
            throw "Incorrect finding IDs in delivery group: $heading"
        }
        foreach ($entry in $delivered[$heading]) {
            $expected = Join-Path $State "self-review-rendered\$($entry['findingId']).md"
            if (-not (Test-ReviewFileIdentity $expected $entry['path'])) { throw "Wrong delivered path for $($entry['findingId'])." }
        }
    }
}

# Independently binds policy classification to each delivered standalone file and
# reconstructs the combined document without relying on the renderer's expected output.
function Assert-ReviewLowConfidenceWarnings {
    param(
        [string] $CombinedPath,
        [string] $RenderedDirectory,
        $Findings,
        [AllowEmptyCollection()] $AuditIds
    )

    $orderedFindings = @(
        @($Findings | Where-Object { $_.origin -ceq 'synthesis' }) +
        @($Findings | Where-Object { $_.origin -cne 'synthesis' })
    )
    $warning = 'Note: this is a low-confidence finding. Consider carefully before accepting the recommendation.'
    [string[]] $standaloneTexts = @()
    foreach ($finding in $orderedFindings) {
        $standalonePath = Join-Path $RenderedDirectory "$($finding.id).md"
        $standalone = [IO.File]::ReadAllText($standalonePath)
        $standalone = $standalone.Replace("`r`n", "`n").Replace("`r", "`n")
        $standaloneTexts += $standalone

        $needsAudit = @($AuditIds) -contains $finding.id
        $hasWarning = $standalone.Contains($warning)
        if ($needsAudit -and -not $hasWarning) {
            throw "Finding $($finding.id) is missing its low-confidence warning."
        }
        if (-not $needsAudit -and $hasWarning) {
            throw "Auto-approved finding $($finding.id) contains a low-confidence warning."
        }
        if ($needsAudit) {
            $prose = [regex]::Replace(
                $standalone,
                "^Title: [^`n]+`n`n\[Copilot speaking\]`n`n",
                ''
            )
            $firstParagraph = [string] ([regex]::Split($prose, "`n`n", 2)[0])
            if ($firstParagraph -cne $warning) {
                throw "Finding $($finding.id) does not lead its prose with the low-confidence warning."
            }
        }
    }

    $combined = [IO.File]::ReadAllText($CombinedPath)
    $combined = $combined.Replace("`r`n", "`n").Replace("`r", "`n")
    # The renderer joins complete standalone bodies with this separator; a rule
    # inside one body must remain indistinguishable from renderer punctuation.
    $expectedCombined = $standaloneTexts -join "`n`n---`n`n"
    if ($combined -cne $expectedCombined) {
        throw 'The combined report does not match the standalone findings in renderer order.'
    }
}
