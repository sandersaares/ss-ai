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

# Extracts a file name without relying on the host platform's directory separator.
function Get-CrossPlatformFileName {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Path
    )

    $segments = @($Path -split '[\\/]+' | Where-Object {
        -not [string]::IsNullOrWhiteSpace([string] $_)
    })
    if ($segments.Count -eq 0) {
        return ''
    }
    return [string] $segments[-1]
}

# Resolves direct executable-valued expressions without following arbitrary
# control flow or searching descendants that may never run.
function Resolve-ExecutableExpression {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Expression,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Bindings
    )

    if ($Expression -is [System.Management.Automation.Language.CommandExpressionAst]) {
        return Resolve-ExecutableExpression -Expression $Expression.Expression -Bindings $Bindings
    }

    if ($Expression -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
        $name = Get-CrossPlatformFileName -Path ([string] $Expression.Value)
        if ($name -match '(?i)\.exe$') {
            $name = $name.Substring(0, $name.Length - 4)
        }
        if (-not [string]::IsNullOrWhiteSpace($name)) {
            return $name
        }
        return $null
    }

    if ($Expression -is [System.Management.Automation.Language.VariableExpressionAst]) {
        $name = [string] $Expression.VariablePath.UserPath
        if ($Bindings.ContainsKey($name)) {
            return [string] $Bindings[$name]
        }
        return $null
    }

    if ($Expression -is [System.Management.Automation.Language.MemberExpressionAst] -and
        $Expression.Member.Extent.Text -ceq 'Source') {
        return Resolve-ExecutableExpression -Expression $Expression.Expression -Bindings $Bindings
    }

    if ($Expression -is [System.Management.Automation.Language.ParenExpressionAst]) {
        return Resolve-ExecutableExpression -Expression $Expression.Pipeline -Bindings $Bindings
    }

    if ($Expression -is [System.Management.Automation.Language.SubExpressionAst]) {
        $statements = @($Expression.SubExpression.Statements)
        if ($statements.Count -ne 1 -or $statements[0] -isnot
            [System.Management.Automation.Language.PipelineAst]) {
            return $null
        }
        return Resolve-ExecutableExpression -Expression $statements[0] -Bindings $Bindings
    }

    if ($Expression -is [System.Management.Automation.Language.PipelineAst]) {
        $elements = @($Expression.PipelineElements)
        if ($elements.Count -notin @(1, 2) -or
            $elements[0] -isnot [System.Management.Automation.Language.CommandAst]) {
            return $null
        }
        if ($elements.Count -eq 2) {
            $select = $elements[1]
            if ($select -isnot [System.Management.Automation.Language.CommandAst] -or
                $select.GetCommandName() -cne 'Select-Object' -or
                $select.Extent.Text -notmatch '(?i)(^|\s)-First\s+[''"]?1[''"]?(?:\s|$)') {
                return $null
            }
        }

        $command = $elements[0]
        if ($command.GetCommandName() -cne 'Get-Command') {
            return $null
        }
        foreach ($argument in @($command.CommandElements | Select-Object -Skip 1)) {
            if ($argument -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
                return Resolve-ExecutableExpression -Expression $argument -Bindings $Bindings
            }
        }
        return $null
    }

    return $null
}

# Reports whether a control-flow node is a trivially unreachable branch.
function Test-UnreachablePowerShellNode {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Node
    )

    $ancestor = $Node.Parent
    while ($null -ne $ancestor) {
        if ($ancestor -is [System.Management.Automation.Language.IfStatementAst]) {
            foreach ($clause in @($ancestor.Clauses)) {
                if ($clause.Item2.Extent.StartOffset -le $Node.Extent.StartOffset -and
                    $clause.Item2.Extent.EndOffset -ge $Node.Extent.EndOffset -and
                    $clause.Item1.Extent.Text.Trim() -ieq '$false') {
                    return $true
                }
            }
        } elseif ($ancestor -is [System.Management.Automation.Language.WhileStatementAst] -and
            $ancestor.Body.Extent.StartOffset -le $Node.Extent.StartOffset -and
            $ancestor.Body.Extent.EndOffset -ge $Node.Extent.EndOffset -and
            $ancestor.Condition.Extent.Text.Trim() -ieq '$false') {
            return $true
        }
        $ancestor = $ancestor.Parent
    }
    return $false
}

# Reports whether an AST node belongs to an executable region of the current
# command rather than an uncalled function or script-block body.
function Test-ExecutablePowerShellNode {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Node
    )

    $ancestor = $Node.Parent
    while ($null -ne $ancestor) {
        if ($ancestor -is [System.Management.Automation.Language.FunctionDefinitionAst]) {
            return $false
        }
        if ($ancestor -is [System.Management.Automation.Language.ScriptBlockExpressionAst]) {
            $invocation = $ancestor.Parent
            if ($invocation -isnot [System.Management.Automation.Language.CommandAst] -or
                $invocation.InvocationOperator -notin @(
                    [System.Management.Automation.Language.TokenKind]::Ampersand,
                    [System.Management.Automation.Language.TokenKind]::Dot
                )) {
                return $false
            }
        }
        $ancestor = $ancestor.Parent
    }
    return $true
}

# Clones executable bindings when a PowerShell script block starts a child
# scope. This keeps parent assignments isolated while allowing the walker to
# resolve commands in the child against the inherited values.
function Copy-ExecutableBindings {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [Collections.Generic.Dictionary[string, string]] $Bindings
    )

    $copy = [Collections.Generic.Dictionary[string, string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    foreach ($entry in $Bindings.GetEnumerator()) {
        $copy[$entry.Key] = $entry.Value
    }
    return $copy
}

# Walks the statically executable PowerShell regions in execution order while
# retaining each command's bindings. Function bodies run only when called, and
# literal control-flow branches do not expose commands that cannot run.
function Add-ExecutablePowerShellStatements {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory = $false)]
        [System.Management.Automation.Language.Ast] $Node,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [Collections.Generic.Dictionary[string, string]] $Bindings,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [Collections.Generic.Dictionary[
            string,
            System.Management.Automation.Language.FunctionDefinitionAst
        ]] $Functions,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [Collections.Generic.HashSet[string]] $ActiveFunctions,

        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [Collections.Generic.List[object]] $Statements
    )

    if ($null -eq $Node) {
        return
    }

    if ($Node -is [System.Management.Automation.Language.ScriptBlockAst]) {
        foreach ($block in @($Node.BeginBlock, $Node.ProcessBlock, $Node.EndBlock)) {
            Add-ExecutablePowerShellStatements -Node $block -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.StatementBlockAst] -or
        $Node -is [System.Management.Automation.Language.NamedBlockAst]) {
        foreach ($statement in @($Node.Statements)) {
            Add-ExecutablePowerShellStatements -Node $statement -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.FunctionDefinitionAst]) {
        $Functions[[string] $Node.Name] = $Node
        return
    }

    if ($Node -is [System.Management.Automation.Language.AssignmentStatementAst]) {
        Add-ExecutablePowerShellStatements -Node $Node.Right -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        if ($Node.Left -is [System.Management.Automation.Language.VariableExpressionAst]) {
            $name = [string] $Node.Left.VariablePath.UserPath
            [void] $Bindings.Remove($name)
            $resolved = Resolve-ExecutableExpression -Expression $Node.Right -Bindings $Bindings
            if ($null -ne $resolved) {
                $Bindings[$name] = [string] $resolved
            }
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.PipelineAst]) {
        foreach ($element in @($Node.PipelineElements)) {
            Add-ExecutablePowerShellStatements -Node $element -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.PipelineChainAst]) {
        Add-ExecutablePowerShellStatements -Node $Node.LhsPipelineChain -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        Add-ExecutablePowerShellStatements -Node $Node.RhsPipeline -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.CommandExpressionAst] -or
        $Node -is [System.Management.Automation.Language.ParenExpressionAst]) {
        $expression = if ($Node -is
            [System.Management.Automation.Language.CommandExpressionAst]) {
            $Node.Expression
        } else {
            $Node.Pipeline
        }
        Add-ExecutablePowerShellStatements -Node $expression -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.SubExpressionAst] -or
        $Node -is [System.Management.Automation.Language.ArrayExpressionAst]) {
        $expressionBody = if ($Node -is
            [System.Management.Automation.Language.SubExpressionAst]) {
            $Node.SubExpression
        } else {
            $Node.SubExpression
        }
        Add-ExecutablePowerShellStatements -Node $expressionBody -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.CommandAst]) {
        $Statements.Add([pscustomobject]@{
            Ast = $Node
            Bindings = Copy-ExecutableBindings -Bindings $Bindings
        })

        $elements = @($Node.CommandElements)
        $commandName = [string] $Node.GetCommandName()
        if (-not [string]::IsNullOrWhiteSpace($commandName) -and
            $Functions.ContainsKey($commandName) -and
            $ActiveFunctions.Add($commandName)) {
            $childBindings = Copy-ExecutableBindings -Bindings $Bindings
            $childFunctions = [Collections.Generic.Dictionary[
                string,
                System.Management.Automation.Language.FunctionDefinitionAst
            ]]::new([StringComparer]::OrdinalIgnoreCase)
            foreach ($entry in $Functions.GetEnumerator()) {
                $childFunctions[$entry.Key] = $entry.Value
            }
            try {
                Add-ExecutablePowerShellStatements -Node $Functions[$commandName].Body `
                    -Bindings $childBindings -Functions $childFunctions `
                    -ActiveFunctions $ActiveFunctions -Statements $Statements
            } finally {
                [void] $ActiveFunctions.Remove($commandName)
            }
            return
        }

        foreach ($element in $elements) {
            if ($element -isnot [System.Management.Automation.Language.ScriptBlockExpressionAst]) {
                continue
            }

            $walkBlock = $false
            $shareBindings = $false
            if ($Node.InvocationOperator -in @(
                [System.Management.Automation.Language.TokenKind]::Ampersand,
                [System.Management.Automation.Language.TokenKind]::Dot
            )) {
                $walkBlock = $true
                $shareBindings = $Node.InvocationOperator -eq
                    [System.Management.Automation.Language.TokenKind]::Dot
            } elseif ($commandName -in @(
                'ForEach-Object', '%', 'foreach-object',
                'Where-Object', '?'
            )) {
                $walkBlock = $true
                $shareBindings = $true
            }

            if (-not $walkBlock) {
                continue
            }
            $blockBindings = if ($shareBindings) {
                $Bindings
            } else {
                Copy-ExecutableBindings -Bindings $Bindings
            }
            Add-ExecutablePowerShellStatements -Node $element.ScriptBlock `
                -Bindings $blockBindings -Functions $Functions `
                -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.IfStatementAst]) {
        foreach ($clause in @($Node.Clauses)) {
            $condition = $clause.Item1.Extent.Text.Trim()
            if ($condition -ieq '$false') {
                continue
            }
            Add-ExecutablePowerShellStatements -Node $clause.Item2 -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
            if ($condition -ieq '$true') {
                return
            }
        }
        Add-ExecutablePowerShellStatements -Node $Node.ElseClause -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.TryStatementAst]) {
        Add-ExecutablePowerShellStatements -Node $Node.Body -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        foreach ($clause in @($Node.CatchClauses)) {
            Add-ExecutablePowerShellStatements -Node $clause.Body -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        Add-ExecutablePowerShellStatements -Node $Node.Finally -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.TrapStatementAst]) {
        Add-ExecutablePowerShellStatements -Node $Node.Body -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.SwitchStatementAst]) {
        foreach ($clause in @($Node.Clauses)) {
            Add-ExecutablePowerShellStatements -Node $clause.Item2 -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        Add-ExecutablePowerShellStatements -Node $Node.Default -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }

    if ($Node -is [System.Management.Automation.Language.WhileStatementAst] -or
        $Node -is [System.Management.Automation.Language.DoWhileStatementAst] -or
        $Node -is [System.Management.Automation.Language.DoUntilStatementAst]) {
        if ($Node.Condition.Extent.Text.Trim() -ine '$false') {
            Add-ExecutablePowerShellStatements -Node $Node.Body -Bindings $Bindings `
                -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        }
        return
    }

    if ($Node -is [System.Management.Automation.Language.ForStatementAst] -or
        $Node -is [System.Management.Automation.Language.ForEachStatementAst]) {
        Add-ExecutablePowerShellStatements -Node $Node.Body -Bindings $Bindings `
            -Functions $Functions -ActiveFunctions $ActiveFunctions -Statements $Statements
        return
    }
}

# Produces executable PowerShell command records with isolated and shared
# script-block scopes applied before consumers interpret individual commands.
function Get-ExecutablePowerShellStatements {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.ScriptBlockAst] $Ast
    )

    $bindings = [Collections.Generic.Dictionary[string, string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    $functions = [Collections.Generic.Dictionary[
        string,
        System.Management.Automation.Language.FunctionDefinitionAst
    ]]::new([StringComparer]::OrdinalIgnoreCase)
    $activeFunctions = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::OrdinalIgnoreCase
    )
    $statements = [Collections.Generic.List[object]]::new()
    Add-ExecutablePowerShellStatements -Node $Ast -Bindings $bindings `
        -Functions $functions -ActiveFunctions $activeFunctions -Statements $statements
    return @($statements)
}

# Parses PowerShell workflow commands while preserving execution position and
# variable reassignment order. Bash events use the dedicated fallback scanner.
function Find-ParsedWorkflowCommands {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref] $tokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -gt 0) {
        return
    }

    foreach ($record in @(Get-ExecutablePowerShellStatements -Ast $ast)) {
        $statement = $record.Ast
        $nativeVariables = $record.Bindings
        $elements = @($statement.CommandElements)
        if ($elements.Count -eq 0) {
            continue
        }
        $executable = $elements[0]
        $isSsAi = $false
        $argumentStart = 1
        if ($statement.InvocationOperator -eq
            [System.Management.Automation.Language.TokenKind]::Dot) {
            $argumentStart = 1
        }
        if ($executable -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $isSsAi = $executable.Value -match '(?i)^(?:.*[\\/])?ss-ai(?:\.exe)?$'
        } elseif ($executable -is [System.Management.Automation.Language.VariableExpressionAst]) {
            $resolved = Resolve-ExecutableExpression -Expression $executable -Bindings $nativeVariables
            $isSsAi = $resolved -ieq 'ss-ai'
            $argumentStart = 1
        } elseif ($executable -is [System.Management.Automation.Language.MemberExpressionAst] -and
            $executable.Expression -is [System.Management.Automation.Language.VariableExpressionAst] -and
            $executable.Member.Extent.Text -ceq 'Source') {
            $resolved = Resolve-ExecutableExpression -Expression $executable -Bindings $nativeVariables
            $isSsAi = $resolved -ieq 'ss-ai'
            $argumentStart = 1
        }
        if (-not $isSsAi -or $elements.Count -lt ($argumentStart + 2)) {
            continue
        }
        $workflow = $elements[$argumentStart]
        $operationNode = $elements[$argumentStart + 1]
        if ($workflow -isnot [System.Management.Automation.Language.StringConstantExpressionAst] -or
            $operationNode -isnot [System.Management.Automation.Language.StringConstantExpressionAst] -or
            $workflow.Value -cne 'workflow' -or
            $operationNode.Value -cne $Operation) {
            continue
        }
        $arguments = @($elements | Select-Object -Skip ($argumentStart + 2) |
            ForEach-Object { $_.Extent.Text.Trim("'`"") })
        if ($arguments -contains '--help' -or $arguments -contains '-h') {
            continue
        }

        [pscustomobject]@{
            Offset = $statement.Extent.StartOffset
            Command = $statement.Extent.Text
            StatementText = $statement.Extent.Text
            Arguments = $arguments
        }
    }
}

# Rejects shell events whose command failed inside an otherwise successful tool call.
function Test-SuccessfulShellEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if ($Event.success -ne $true -or
        $Event.tool_name -notmatch '(^|\.)(powershell|bash)$') {
        return $false
    }

    $getProperty = {
        param([object] $Value, [string] $Name)

        if ($Value -is [Collections.IDictionary]) {
            return $Value[$Name]
        }
        $property = if ($null -ne $Value) {
            $Value.PSObject.Properties[$Name]
        } else {
            $null
        }
        if ($null -ne $property) {
            return $property.Value
        }
    }
    $results = @(
        (& $getProperty -Value $Event -Name 'result')
        (& $getProperty -Value $Event -Name 'tool_result')
    )
    foreach ($result in $results) {
        if ($null -eq $result) {
            continue
        }
        $contents = & $getProperty -Value $result -Name 'contents'
        foreach ($entry in @($contents)) {
            $type = & $getProperty -Value $entry -Name 'type'
            $exitCode = & $getProperty -Value $entry -Name 'exitCode'
            if (($type -ceq 'shell_exit' -or $null -ne $exitCode) -and
                [int] $exitCode -ne 0) {
                return $false
            }
        }

        $content = if ($result -is [string]) {
            $result
        } else {
            & $getProperty -Value $result -Name 'content'
        }
        if ([string] $content -match
            '(?i)<shellId:\s*[^\s>]+\s+completed with exit code\s+(?!0\b)\d+>') {
            return $false
        }
    }

    return $true
}

# Removes Bash comments per line while preserving quoted hash characters,
# quoted text, and source offsets for later commands.
function Remove-UnquotedBashComment {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Command
    )

    $builder = [Text.StringBuilder]::new()
    $inSingleQuote = $false
    $inDoubleQuote = $false
    $inAnsiCQuote = $false
    $escaped = $false
    $inComment = $false
    $previousCharacterWasEscaped = $false
    for ($index = 0; $index -lt $Command.Length; $index++) {
        $character = $Command[$index]
        if ($inComment) {
            if ($character -eq "`n" -or $character -eq "`r") {
                $inComment = $false
                [void] $builder.Append($character)
            } else {
                [void] $builder.Append(' ')
            }
            continue
        }
        if ($escaped) {
            [void] $builder.Append($character)
            $escaped = $false
            $previousCharacterWasEscaped = $true
            continue
        }
        if ($inAnsiCQuote) {
            [void] $builder.Append($character)
            if ($character -eq '\') {
                $escaped = $true
            } elseif ($character -eq "'") {
                $inAnsiCQuote = $false
            }
            $previousCharacterWasEscaped = $false
            continue
        }
        if (-not $inSingleQuote -and -not $inDoubleQuote -and
            $character -eq '$' -and $index + 1 -lt $Command.Length -and
            $Command[$index + 1] -eq "'") {
            [void] $builder.Append($character)
            [void] $builder.Append("'")
            $index++
            $inAnsiCQuote = $true
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq '\' -and -not $inSingleQuote) {
            [void] $builder.Append($character)
            $escaped = $true
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq "'" -and -not $inDoubleQuote) {
            $inSingleQuote = -not $inSingleQuote
            [void] $builder.Append($character)
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq '"' -and -not $inSingleQuote) {
            $inDoubleQuote = -not $inDoubleQuote
            [void] $builder.Append($character)
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq '#' -and -not $inSingleQuote -and -not $inDoubleQuote -and
            ($index -eq 0 -or
                (-not $previousCharacterWasEscaped -and
                    $Command[$index - 1] -match '[\s;&|]'))) {
            $inComment = $true
            [void] $builder.Append(' ')
            continue
        }
        [void] $builder.Append($character)
        $previousCharacterWasEscaped = $false
    }
    return $builder.ToString()
}

# Splits Bash command text at unquoted control operators while retaining source
# offsets and replacing comments with equal-length whitespace.
function Split-BashCommandSegments {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Command
    )

    $builder = [Text.StringBuilder]::new($Command.Length)
    $separators = [Collections.Generic.List[object]]::new()
    $inSingleQuote = $false
    $inDoubleQuote = $false
    $inAnsiCQuote = $false
    $escaped = $false
    $inComment = $false
    $previousCharacterWasEscaped = $false

    for ($index = 0; $index -lt $Command.Length; $index++) {
        $character = $Command[$index]
        if ($inComment) {
            if ($character -ne "`r" -and $character -ne "`n") {
                [void] $builder.Append(' ')
                continue
            }
            $inComment = $false
        }
        if ($escaped) {
            [void] $builder.Append($character)
            $escaped = $false
            $previousCharacterWasEscaped = $true
            continue
        }
        if ($inAnsiCQuote) {
            [void] $builder.Append($character)
            if ($character -eq '\') {
                $escaped = $true
            } elseif ($character -eq "'") {
                $inAnsiCQuote = $false
            }
            $previousCharacterWasEscaped = $false
            continue
        }
        if (-not $inSingleQuote -and -not $inDoubleQuote -and
            $character -eq '$' -and $index + 1 -lt $Command.Length -and
            $Command[$index + 1] -eq "'") {
            [void] $builder.Append($character)
            [void] $builder.Append("'")
            $index++
            $inAnsiCQuote = $true
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq '\' -and -not $inSingleQuote) {
            [void] $builder.Append($character)
            $escaped = $true
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq "'" -and -not $inDoubleQuote) {
            $inSingleQuote = -not $inSingleQuote
            [void] $builder.Append($character)
            $previousCharacterWasEscaped = $false
            continue
        }
        if ($character -eq '"' -and -not $inSingleQuote) {
            $inDoubleQuote = -not $inDoubleQuote
            [void] $builder.Append($character)
            $previousCharacterWasEscaped = $false
            continue
        }
        if (-not $inSingleQuote -and -not $inDoubleQuote) {
            if ($character -eq '#' -and
                ($index -eq 0 -or
                    (-not $previousCharacterWasEscaped -and
                        $Command[$index - 1] -match '[\s;&|]'))) {
                $inComment = $true
                [void] $builder.Append(' ')
                continue
            }

            $separatorLength = 0
            $isRedirectionAmpersand = $character -eq '&' -and (
                ($index -gt 0 -and
                    -not $previousCharacterWasEscaped -and
                    $Command[$index - 1] -in @('<', '>')) -or
                ($index + 1 -lt $Command.Length -and
                    $Command[$index + 1] -eq '>')
            )
            if (-not $isRedirectionAmpersand -and
                ($character -eq '&' -or $character -eq '|') -and
                $index + 1 -lt $Command.Length -and
                $Command[$index + 1] -eq $character) {
                $separatorLength = 2
            } elseif (-not $isRedirectionAmpersand -and
                $character -in @(';', '&', '|', "`r", "`n")) {
                $separatorLength = 1
                if ($character -eq "`r" -and
                    $index + 1 -lt $Command.Length -and
                    $Command[$index + 1] -eq "`n") {
                    $separatorLength = 2
                }
            }

            if ($separatorLength -gt 0) {
                $separators.Add([pscustomobject]@{
                    Offset = $index
                    Length = $separatorLength
                })
                [void] $builder.Append($Command.Substring($index, $separatorLength))
                $index += $separatorLength - 1
                continue
            }
        }
        [void] $builder.Append($character)
        $previousCharacterWasEscaped = $false
    }

    $text = $builder.ToString()
    $segmentStart = 0
    foreach ($separator in $separators) {
        [pscustomobject]@{
            Offset = $segmentStart
            Text = $text.Substring($segmentStart, $separator.Offset - $segmentStart)
        }
        $segmentStart = $separator.Offset + $separator.Length
    }
    [pscustomobject]@{
        Offset = $segmentStart
        Text = $text.Substring($segmentStart)
    }
}

# Identifies silent variable assignments and Set-StrictMode boilerplate permitted
# before a refill invocation.
function Test-AllowedRefillPrecedingStatement {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.StatementAst] $Statement
    )

    if ($Statement -is
        [System.Management.Automation.Language.AssignmentStatementAst]) {
        # Command-bearing assignments can emit the receipt-like evidence that
        # this integrity check exists to reject before the actual invocation.
        $containsExecutableExpression = @($Statement.Right.FindAll({
                param($Node)
                $Node -is [System.Management.Automation.Language.CommandAst] -or
                    $Node -is
                        [System.Management.Automation.Language.InvokeMemberExpressionAst] -or
                    $Node -is
                        [System.Management.Automation.Language.ScriptBlockExpressionAst]
            }, $true)).Count -gt 0
        return -not $containsExecutableExpression
    }
    if ($Statement -isnot
        [System.Management.Automation.Language.PipelineAst]) {
        return $false
    }

    $elements = @($Statement.PipelineElements)
    return $elements.Count -eq 1 -and
        $elements[0] -is [System.Management.Automation.Language.CommandAst] -and
        $elements[0].GetCommandName() -ieq 'Set-StrictMode'
}

# Reports actual cargo or rustc invocations in a shell command, excluding text
# mentions and trivially unreachable PowerShell code.
function Test-ProhibitedBuildInvocation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if ($Event.tool_name -notmatch '(^|\.)(powershell|bash)$') {
        return $false
    }
    $command = Get-EventCommand -Event $Event
    if ($Event.tool_name -match '(^|\.)bash$') {
        return $command -match '(?i)(?:^|[;&|\r\n]\s*)(?:&\s*)?(?:[^\s;&|"'']*[\\/])?(?:cargo|rustc)(?:\s|$)'
    }
    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $command, [ref] $tokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -gt 0) {
        return $false
    }
    foreach ($record in @(Get-ExecutablePowerShellStatements -Ast $ast)) {
        $statement = $record.Ast
        $bindings = $record.Bindings
        $elements = @($statement.CommandElements)
        if ($elements.Count -eq 0) {
            continue
        }
        $name = $statement.GetCommandName()
        if ([string]::IsNullOrWhiteSpace($name) -or
            $elements[0] -is [System.Management.Automation.Language.VariableExpressionAst]) {
            $resolved = Resolve-ExecutableExpression -Expression $elements[0] -Bindings $bindings
            if ($null -ne $resolved) {
                $name = $resolved
            }
        } elseif ($elements[0] -is [System.Management.Automation.Language.MemberExpressionAst]) {
            $resolved = Resolve-ExecutableExpression -Expression $elements[0] -Bindings $bindings
            if ($null -ne $resolved) {
                $name = $resolved
            }
        }
        if ((Get-CrossPlatformFileName -Path $name) -match
            '^(?i:cargo|rustc)(?:\.exe)?$') {
            return $true
        }
    }
    return $false
}

# Locates the end of a Bash word without evaluating it. Keeping quote and
# escape interpretation in a forward scan avoids regex backtracking on long
# environment values.
function Get-BashWordEnd {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text,

        [Parameter(Mandatory)]
        [int] $StartIndex
    )

    $inSingleQuote = $false
    $inDoubleQuote = $false
    $inAnsiCQuote = $false
    $escaped = $false

    for ($index = $StartIndex; $index -lt $Text.Length; $index++) {
        $character = $Text[$index]
        if ($escaped) {
            $escaped = $false
            continue
        }
        if ($inAnsiCQuote) {
            if ($character -eq '\') {
                $escaped = $true
            } elseif ($character -eq "'") {
                $inAnsiCQuote = $false
            }
            continue
        }
        if (-not $inSingleQuote -and -not $inDoubleQuote -and
            $character -eq '$' -and $index + 1 -lt $Text.Length -and
            $Text[$index + 1] -eq "'") {
            $inAnsiCQuote = $true
            $index++
            continue
        }
        if ($character -eq '\' -and -not $inSingleQuote) {
            $escaped = $true
            continue
        }
        if ($character -eq "'" -and -not $inDoubleQuote) {
            $inSingleQuote = -not $inSingleQuote
            continue
        }
        if ($character -eq '"' -and -not $inSingleQuote) {
            $inDoubleQuote = -not $inDoubleQuote
            continue
        }
        if (-not $inSingleQuote -and -not $inDoubleQuote -and
            ($character -match '\s' -or $character -in @(';', '&', '|'))) {
            return $index
        }
    }

    return $Text.Length
}

# Finds executed native workflow commands and records their statement position
# so compound PowerShell calls preserve ordering.
function Find-NativeWorkflowCommands {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    if (-not (Test-SuccessfulShellEvent -Event $Event)) {
        return
    }
    $command = Get-EventCommand -Event $Event
    if ($Event.tool_name -match '(^|\.)powershell$') {
        foreach ($match in @(Find-ParsedWorkflowCommands -Command $command -Operation $Operation)) {
            [pscustomobject]@{
                Event = $Event
                Offset = $match.Offset
                Command = $match.Command
                StatementText = $match.StatementText
                Arguments = $match.Arguments
                Script = $command
            }
        }
        return
    }

    $pattern = (
        '(?is)\A' +
        '(?<executable>"(?:\\.|[^"\\])*"|''[^'']+''|(?:\\.|[^\s;&|''"=\\])+)\s+workflow\s+' +
        [regex]::Escape($Operation) + '\b(?<rest>.*)'
    )
    foreach ($segment in @(Split-BashCommandSegments -Command $command)) {
        $commandStart = 0
        while ($commandStart -lt $segment.Text.Length -and
            [char]::IsWhiteSpace($segment.Text[$commandStart])) {
            $commandStart++
        }
        if ($commandStart -lt $segment.Text.Length -and
            $segment.Text[$commandStart] -in @('{', '(')) {
            $commandStart++
            while ($commandStart -lt $segment.Text.Length -and
                [char]::IsWhiteSpace($segment.Text[$commandStart])) {
                $commandStart++
            }
        }

        while ($commandStart -lt $segment.Text.Length) {
            $wordEnd = Get-BashWordEnd -Text $segment.Text -StartIndex $commandStart
            $word = $segment.Text.Substring($commandStart, $wordEnd - $commandStart)
            $equalsIndex = $word.IndexOf('=')
            $isEnvironmentAssignment = $equalsIndex -gt 0
            for ($index = 0; $isEnvironmentAssignment -and $index -lt $equalsIndex; $index++) {
                $isNameCharacter = if ($index -eq 0) {
                    [string] $word[$index] -cmatch '[A-Z_a-z]'
                } else {
                    [string] $word[$index] -cmatch '[0-9A-Z_a-z]'
                }
                $isEnvironmentAssignment = $isNameCharacter
            }

            if (-not $isEnvironmentAssignment) {
                break
            }

            $commandStart = $wordEnd
            while ($commandStart -lt $segment.Text.Length -and
                [char]::IsWhiteSpace($segment.Text[$commandStart])) {
                $commandStart++
            }
        }

        $matchText = $segment.Text.Substring($commandStart)
        $match = [regex]::Match($matchText, $pattern)
        if (-not $match.Success) {
            continue
        }
        $executable = $match.Groups['executable'].Value.Trim("'", '"')
        if ((Get-CrossPlatformFileName -Path $executable) -notmatch
            '^(?i:ss-ai)(?:\.exe)?$') {
            continue
        }
        $statement = $segment.Text.Substring(
            0, $commandStart + $match.Length
        ).Trim()
        $argumentsText = $match.Groups['rest'].Value.Trim()
        $arguments = @([regex]::Matches(
            $argumentsText,
            '"[^"]*"|''[^'']*''|\S+'
        ) | ForEach-Object { $_.Value.Trim("'`"") })
        if ($arguments -contains '--help' -or $arguments -contains '-h') {
            continue
        }
        [pscustomobject]@{
            Event = $Event
            Offset = $segment.Offset + $commandStart
            Command = $statement
            StatementText = $statement
            Arguments = $arguments
            Script = $command
        }
    }
}

# Recognizes a successfully executed native workflow command, not a mention.
function Test-NativeWorkflowCommand {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    return @(Find-NativeWorkflowCommands -Event $Event -Operation $Operation).Count -gt 0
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

# Determines whether path spelling is case-sensitive at an existing workspace
# component, conservatively retaining case sensitivity when no probe is possible.
function Test-WorkspacePathCaseInsensitive {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $probePath = [IO.Path]::GetFullPath($Workspace)
    while (Test-Path -LiteralPath $probePath) {
        $parent = [IO.Path]::GetDirectoryName($probePath)
        if ([string]::IsNullOrEmpty($parent)) {
            return $false
        }

        $name = [IO.Path]::GetFileName($probePath)
        $characterIndex = [Array]::FindIndex(
            $name.ToCharArray(),
            [Predicate[char]] { [char]::IsLetter($args[0]) }
        )
        if ($characterIndex -ge 0) {
            $toggledCharacter = if ([char]::IsUpper($name[$characterIndex])) {
                [char]::ToLowerInvariant($name[$characterIndex])
            } else {
                [char]::ToUpperInvariant($name[$characterIndex])
            }
            $characters = $name.ToCharArray()
            $characters[$characterIndex] = $toggledCharacter
            $variantPath = Join-Path $parent ([string]::new($characters))
            return Test-Path -LiteralPath $variantPath
        }

        $probePath = $parent
    }

    return $false
}

# Recognizes the one durable precursor queue path while accepting absolute and
# relative spellings resolved from the delivered workspace.
function Test-PrecursorQueuePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $Command
    )

    $match = [regex]::Match(
        $Command,
        '(?i)(?:^|\s)--queue-path(?:\s+|=)(?<path>"[^"]*"|''[^'']*''|[^''"\s;&|]+)(?=\s|$|[;&|)])'
    )
    if (-not $match.Success) {
        return $false
    }

    $path = $match.Groups['path'].Value.Trim()
    if ($path.Length -ge 2 -and
        (($path[0] -eq '"' -and $path[$path.Length - 1] -eq '"') -or
         ($path[0] -eq "'" -and $path[$path.Length - 1] -eq "'"))) {
        $path = $path.Substring(1, $path.Length - 2)
    }
    $resolvedPath = Resolve-WorkspacePath -Workspace $Workspace -Path $path
    $expectedPath = Resolve-WorkspacePath -Workspace $Workspace `
        -Path 'review-filter\group-queue.json'
    $comparison = if (Test-WorkspacePathCaseInsensitive -Workspace $Workspace) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    return [string]::Equals($resolvedPath, $expectedPath, $comparison)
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
        foreach ($command in @(Find-NativeWorkflowCommands `
            -Event $Events[$index] -Operation $Operation)) {
            $matches.Add([pscustomobject]@{
                Index = $index
                Offset = $command.Offset
                Order = ($index * 1000000) + $command.Offset
                Event = $Events[$index]
                Command = $command.Command
                StatementText = $command.StatementText
                Arguments = $command.Arguments
                Script = $command.Script
            })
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
        if ($event.success -ne $true) {
            continue
        }
        $isNativeObservation = $event.tool_name -match '(^|\.)(view|grep)$'
        $isShellObservation = -not $Expected -and
            $event.tool_name -match '(^|\.)(powershell|bash)$'
        if (-not $isNativeObservation -and -not $isShellObservation) {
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

# Finds literal paths passed to .NET file-body readers while excluding text mentions.
function Get-PowerShellFileReadPathValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command
    )

    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref] $tokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -ne 0) {
        return
    }

    $functionDefinitions = @($ast.FindAll({
        param($Candidate)
        $Candidate -is
            [System.Management.Automation.Language.FunctionDefinitionAst]
    }, $true))
    $calledFunctions = @{}
    foreach ($candidateCommand in @($ast.FindAll({
        param($Candidate)
        $Candidate -is [System.Management.Automation.Language.CommandAst]
    }, $true))) {
        $insideFunction = @($functionDefinitions | Where-Object {
            $candidateCommand.Extent.StartOffset -ge $_.Body.Extent.StartOffset -and
            $candidateCommand.Extent.EndOffset -le $_.Body.Extent.EndOffset
        }).Count -ne 0
        if (-not $insideFunction) {
            $calledFunctions[[string] $candidateCommand.GetCommandName()] = $true
        }
    }

    foreach ($node in @($ast.FindAll({
        param($Candidate)
        $Candidate -is
            [System.Management.Automation.Language.InvokeMemberExpressionAst]
    }, $true))) {
        if (-not $node.Static -or
            $node.Expression.Extent.Text -notmatch
                '^\[(?:System\.)?IO\.File\]$' -or
            $node.Member.Extent.Text -notmatch '^ReadAll(?:Text|Lines)$' -or
            $node.Arguments.Count -eq 0 -or
            $node.Arguments[0] -isnot
                [System.Management.Automation.Language.StringConstantExpressionAst]) {
            continue
        }
        $insideUncalledFunction = @($functionDefinitions | Where-Object {
            $node.Extent.StartOffset -ge $_.Body.Extent.StartOffset -and
            $node.Extent.EndOffset -le $_.Body.Extent.EndOffset -and
            -not $calledFunctions.ContainsKey([string] $_.Name)
        }).Count -ne 0
        if ($insideUncalledFunction) {
            continue
        }
        [string] $node.Arguments[0].Value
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

    Get-PowerShellFileReadPathValues -Command $Command
    $parseTokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref] $parseTokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -eq 0) {
        $functionDefinitions = @($ast.FindAll({
            param($Candidate)
            $Candidate -is
                [System.Management.Automation.Language.FunctionDefinitionAst]
        }, $true))
        $calledFunctions = @{}
        $commands = @($ast.FindAll({
            param($Candidate)
            $Candidate -is [System.Management.Automation.Language.CommandAst]
        }, $true))
        foreach ($candidateCommand in $commands) {
            $insideFunction = @($functionDefinitions | Where-Object {
                $candidateCommand.Extent.StartOffset -ge $_.Body.Extent.StartOffset -and
                $candidateCommand.Extent.EndOffset -le $_.Body.Extent.EndOffset
            }).Count -ne 0
            if (-not $insideFunction) {
                $calledFunctions[[string] $candidateCommand.GetCommandName()] = $true
            }
        }

        $quotedToken = '"(?<double>[^"]*)"|''(?<single>[^'']*)''|(?<plain>\S+)'
        foreach ($candidateCommand in $commands) {
            $insideUncalledFunction = @($functionDefinitions | Where-Object {
                $candidateCommand.Extent.StartOffset -ge $_.Body.Extent.StartOffset -and
                $candidateCommand.Extent.EndOffset -le $_.Body.Extent.EndOffset -and
                -not $calledFunctions.ContainsKey([string] $_.Name)
            }).Count -ne 0
            if ($insideUncalledFunction) {
                continue
            }

            $tokens = @([regex]::Matches(([string] $candidateCommand.Extent.Text).Trim(), $quotedToken) |
                ForEach-Object {
                    if ($_.Groups['double'].Success) { $_.Groups['double'].Value }
                    elseif ($_.Groups['single'].Success) { $_.Groups['single'].Value }
                    else { $_.Groups['plain'].Value }
                })
            if ($tokens.Count -eq 0) {
                continue
            }
            $commandIndex = if ($tokens[0] -ceq '&' -and $tokens.Count -gt 1) { 1 } else { 0 }
            $operation = Get-CrossPlatformFileName -Path ([string] $tokens[$commandIndex])
            Get-FileReadOperands -Tokens $tokens -CommandIndex $commandIndex `
                -Operation $operation
        }
        return
    }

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
        $operation = Get-CrossPlatformFileName -Path ([string] $tokens[$commandIndex])
        Get-FileReadOperands -Tokens $tokens -CommandIndex $commandIndex `
            -Operation $operation
    }
}

# Extracts path operands from one parsed shell command.
function Get-FileReadOperands {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Tokens,

        [Parameter(Mandatory)]
        [int] $CommandIndex,

        [Parameter(Mandatory)]
        [string] $Operation
    )

    if ($Operation -match '(?i)^(rg|grep)$') {
        if ($Operation -ieq 'rg') {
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
        } else {
            $optionsWithValues = @(
                '-A', '-B', '-C', '-d', '-D', '-f', '-m',
                '--after-context', '--before-context', '--binary-files', '--context',
                '--devices', '--directories', '--exclude', '--exclude-dir', '--exclude-from',
                '--file', '--group-separator', '--include', '--label', '--max-count'
            )
        }
        $patternOptions = @('-e', '--regexp')
        $patternSeen = $false
        $optionsEnded = $false
        for ($index = $CommandIndex + 1; $index -lt $Tokens.Count; $index++) {
            $token = [string] $Tokens[$index]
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
        return
    }

    if ($Operation -match '(?i)^(view|cat|head|tail|sed)$') {
        for ($index = $CommandIndex + 1; $index -lt $Tokens.Count; $index++) {
            if (-not ([string] $Tokens[$index]).StartsWith('-')) {
                $Tokens[$index]
            }
        }
        return
    }
    if ($Operation -notin @('Get-Content', 'Select-String')) {
        return
    }

    $patternSeen = $false
    for ($index = $CommandIndex + 1; $index -lt $Tokens.Count; $index++) {
        $token = [string] $Tokens[$index]
        $option = ($token -split '[:=]', 2)[0]
        $inlineValue = if ($token.Length -gt $option.Length) {
            $token.Substring($option.Length + 1)
        } else {
            $null
        }
        if ($option -match '^-?(Path|LiteralPath|File|Files)$') {
            if ($null -ne $inlineValue) {
                $inlineValue
            } elseif ($index + 1 -lt $Tokens.Count) {
                $Tokens[$index + 1]
                $index++
            }
        } elseif ($Operation -ieq 'Select-String' -and
            $option -ieq '-Pattern') {
            $patternSeen = $true
            if ($null -eq $inlineValue -and $index + 1 -lt $Tokens.Count) {
                $index++
            }
        } elseif ($Operation -ieq 'Get-Content' -and
            -not $token.StartsWith('-')) {
            $token
        } elseif ($Operation -ieq 'Select-String' -and
            -not $token.StartsWith('-')) {
            if ($patternSeen) {
                $token
            } else {
                $patternSeen = $true
            }
        }
    }
}

# Reports whether parsed command arguments contain a distinct option with a
# non-empty value, including the accepted inline option-value form.
function Test-ParsedOptionValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyCollection()]
        [object[]] $Arguments,

        [Parameter(Mandatory)]
        [string] $Name
    )

    $option = "--$Name"
    for ($index = 0; $index -lt $Arguments.Count; $index++) {
        $token = ([string] $Arguments[$index]).Trim()
        $value = $null
        if ($token -ieq $option) {
            if ($index + 1 -lt $Arguments.Count) {
                $value = ([string] $Arguments[$index + 1]).Trim()
            }
        } elseif ($token.StartsWith("$option=", [StringComparison]::OrdinalIgnoreCase)) {
            $value = $token.Substring($option.Length + 1).Trim()
        }

        if ($null -eq $value -or $value.Length -eq 0 -or $value.StartsWith('-')) {
            continue
        }
        if ($value.Length -ge 2 -and
            (($value[0] -eq '"' -and $value[-1] -eq '"') -or
             ($value[0] -eq "'" -and $value[-1] -eq "'"))) {
            $value = $value.Substring(1, $value.Length - 2).Trim()
        }
        if (-not [string]::IsNullOrWhiteSpace($value)) {
            return $true
        }
    }
    return $false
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
        $hasValues = $true
        foreach ($name in @('manifest-path', 'assignment-path', 'decision-path')) {
            if (-not (Test-ParsedOptionValue -Arguments $record.Arguments -Name $name)) {
                $hasValues = $false
            }
        }
        if ($hasValues) {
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
            Test-ProhibitedBuildInvocation -Event $_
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
        $eventSucceeded = Test-SuccessfulShellEvent -Event $event
        if ($eventSucceeded -or $Action -ieq 'complete-worker') {
            $command = Get-EventCommand -Event $event
            if ([string]::IsNullOrWhiteSpace($command)) {
                continue
            }
            $statements = [Collections.Generic.List[object]]::new()
            if ($event.tool_name -match '(^|\.)powershell$') {
                $tokens = $null
                $parseErrors = $null
                $ast = [System.Management.Automation.Language.Parser]::ParseInput(
                    $command, [ref] $tokens, [ref] $parseErrors
                )
                if ($parseErrors.Count -eq 0) {
                    $executableRecords = @(Get-ExecutablePowerShellStatements -Ast $ast)
                    foreach ($record in $executableRecords) {
                        $node = $record.Ast
                        $bindings = $record.Bindings
                        $elements = @($node.CommandElements)
                        if ($elements.Count -eq 0) {
                            continue
                        }
                        $resolvedExecutable = Resolve-ExecutableExpression `
                            -Expression $elements[0] -Bindings $bindings
                        if ($null -eq $resolvedExecutable -or
                            $resolvedExecutable -ine $Script) {
                            continue
                        }

                        $topLevelStatements = @($ast.EndBlock.Statements)
                        $containingStatement = @($topLevelStatements | Where-Object {
                            $_.Extent.StartOffset -le $node.Extent.StartOffset -and
                            $_.Extent.EndOffset -ge $node.Extent.EndOffset
                        } | Select-Object -First 1)
                        $invocationPipeline = if ($containingStatement.Count -eq 1) {
                            $containingStatement[0]
                        } else {
                            $null
                        }
                        $chainsUseAndAnd = $true
                        # Only an all-AndAnd left spine makes the stub the
                        # unambiguously leading invocation before a later RHS
                        # command can produce the shell failure.
                        while ($invocationPipeline -is
                            [System.Management.Automation.Language.PipelineChainAst]) {
                            if ($invocationPipeline.Operator -ne
                                [System.Management.Automation.Language.TokenKind]::AndAnd) {
                                $chainsUseAndAnd = $false
                                break
                            }
                            $invocationPipeline = $invocationPipeline.LhsPipelineChain
                        }
                        $invocationIsTopLevel = $chainsUseAndAnd -and
                            $invocationPipeline -is
                                [System.Management.Automation.Language.PipelineAst] -and
                            @($invocationPipeline.PipelineElements |
                                Where-Object { $_ -eq $node }).Count -eq 1
                        $hasPrecedingCommand = -not $invocationIsTopLevel
                        foreach ($topLevelStatement in $topLevelStatements) {
                            if ($topLevelStatement.Extent.EndOffset -gt
                                $node.Extent.StartOffset) {
                                break
                            }
                            if (-not (Test-AllowedRefillPrecedingStatement `
                                -Statement $topLevelStatement)) {
                                $hasPrecedingCommand = $true
                            }
                        }

                        $actionValue = $null
                        $groupId = $null
                        for ($elementIndex = 1; $elementIndex -lt $elements.Count; $elementIndex++) {
                            if ($elementIndex + 1 -ge $elements.Count -or
                                $elements[$elementIndex] -isnot
                                    [System.Management.Automation.Language.CommandParameterAst]) {
                                continue
                            }
                            $parameter = [string] $elements[$elementIndex].ParameterName
                            $value = $elements[$elementIndex + 1]
                            if ($value -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
                                if ($parameter -ieq 'Action') {
                                    $actionValue = [string] $value.Value
                                } elseif ($parameter -ieq 'GroupId') {
                                    $groupId = [string] $value.Value
                                }
                            }
                        }
                        if ($actionValue -ine $Action) {
                            continue
                        }
                        $statements.Add([pscustomobject]@{
                            Offset = $node.Extent.StartOffset
                            EndOffset = $node.Extent.EndOffset
                            Command = $node.Extent.Text
                            Arguments = @($elements | Select-Object -Skip 1 |
                                ForEach-Object { $_.Extent.Text })
                            GroupId = $groupId
                            HasPrecedingCommand = $hasPrecedingCommand
                            HasFollowingCommand = @($executableRecords | Where-Object {
                                $_.Ast.Extent.StartOffset -gt $node.Extent.EndOffset
                            }).Count -gt 0
                        })
                    }
                }
            } else {
                $commandWithoutComments = Remove-UnquotedBashComment -Command $command
                $scriptPattern = '(?:[^\s;]*[\\/])?' +
                    [regex]::Escape($Script)
                $invocationPattern =
                    '(?:(?:pwsh|powershell)(?:\.exe)?' +
                    '(?:\s+(?:-[^\s;&|]+))*\s+-File\s+)?' +
                    $scriptPattern
                foreach ($match in [regex]::Matches(
                    $commandWithoutComments,
                    '(?im)(?:\A|&&|\|\||[;{}\r\n])\s*(?:&\s*)?' +
                    $invocationPattern +
                    '\b[^\r\n;]*-Action\s+' +
                    [regex]::Escape($Action) + '\b[^\r\n;&|]*'
                )) {
                    $endOffset = $match.Index + $match.Length
                    $prefix = $commandWithoutComments.Substring(0, $match.Index)
                    $remainder = $commandWithoutComments.Substring($endOffset)
                    $statements.Add([pscustomobject]@{
                        Offset = $match.Index
                        EndOffset = $endOffset
                        Command = $match.Value.Trim()
                        Arguments = @()
                        GroupId = ([regex]::Match(
                            $match.Value,
                            '(?i)-GroupId\s+(?<group>group-00[123])\b'
                        ).Groups['group'].Value)
                        HasPrecedingCommand = $prefix -match '\S'
                        HasFollowingCommand = $remainder -match
                            '(?m)(?:\A|&&|\|\||[;&|]|\r?\n)\s*(?![&#]|\s*$)\S+'
                    })
                }
            }
            foreach ($statement in $statements) {
                if (-not $eventSucceeded -and
                    ($statement.HasPrecedingCommand -or
                     -not $statement.HasFollowingCommand -or
                     -not (Test-CompleteWorkerReceipt -Event $event `
                         -GroupId $statement.GroupId))) {
                    continue
                }
                $result.Add([pscustomobject]@{
                    Index = $index
                    Offset = $statement.Offset
                    Order = ($index * 1000000) + $statement.Offset
                    Event = $event
                    Command = $statement.Command
                    StatementText = $statement.Command
                    Arguments = $statement.Arguments
                    GroupId = $statement.GroupId
                    Script = $command
                })
            }
        }
    }
    return @($result)
}

# Extracts compact native JSON receipts from successful command output.
function Get-JsonReceiptsFromEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    $results = if ($Event -is [Collections.IDictionary]) {
        @($Event['result'], $Event['tool_result'])
    } else {
        $resultProperty = $Event.PSObject.Properties['result']
        $toolResultProperty = $Event.PSObject.Properties['tool_result']
        @(
            $(if ($null -ne $resultProperty) { $resultProperty.Value })
            $(if ($null -ne $toolResultProperty) { $toolResultProperty.Value })
        )
    }
    if (@($results | Where-Object { $null -ne $_ }).Count -eq 0) {
        return $null
    }
    $receipts = [Collections.Generic.List[hashtable]]::new()
    foreach ($result in $results) {
        if ($null -eq $result) {
            continue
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
                $receipts.Add(($line | ConvertFrom-Json -AsHashtable))
            } catch {
                continue
            }
        }
        foreach ($match in [regex]::Matches(
            [string] $content,
            '(?s)\{[^{}\r\n]*(?:\r?\n)[^{}]*\}'
        )) {
            try {
                $receipts.Add(($match.Value | ConvertFrom-Json -AsHashtable))
            } catch {
                continue
            }
        }
    }
    return @($receipts)
}

# Verifies the receipt fields for a parsed refill invocation in a failed
# compound event. The caller separately requires a later command.
function Test-CompleteWorkerReceipt {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [AllowNull()]
        [string] $GroupId
    )

    if ([string]::IsNullOrWhiteSpace($GroupId)) {
        return $false
    }
    $results = if ($Event -is [Collections.IDictionary]) {
        @($Event['result'], $Event['tool_result'])
    } else {
        $resultProperty = $Event.PSObject.Properties['result']
        $toolResultProperty = $Event.PSObject.Properties['tool_result']
        @(
            $(if ($null -ne $resultProperty) { $resultProperty.Value })
            $(if ($null -ne $toolResultProperty) { $toolResultProperty.Value })
        )
    }
    foreach ($result in $results) {
        if ($null -eq $result) {
            continue
        }
        $content = if ($result -is [Collections.IDictionary]) {
            $result['content']
        } else {
            $property = $result.PSObject.Properties['content']
            if ($null -ne $property) { $property.Value } else { $null }
        }
        $trimmedContent = ([string] $content).Trim()
        if ([string]::IsNullOrWhiteSpace($trimmedContent)) {
            continue
        }
        $receiptMatch = [regex]::Match(
            $trimmedContent,
            '(?s)\A(?<receipt>\{[^{}]*\})(?=\r?\n|\z|<)'
        )
        if (-not $receiptMatch.Success) {
            return $false
        }
        try {
            $receipt = $receiptMatch.Groups['receipt'].Value |
                ConvertFrom-Json -AsHashtable
        } catch {
            continue
        }
        $activeWorkerCount = 0
        if ($receipt -is [Collections.IDictionary] -and
            $receipt.ContainsKey('groupId') -and
            $receipt.ContainsKey('activeWorkerCount') -and
            $receipt.ContainsKey('nextAction') -and
            [string] $receipt.groupId -ceq $GroupId -and
            [int]::TryParse(
                [string] $receipt.activeWorkerCount,
                [ref] $activeWorkerCount
            ) -and
            $activeWorkerCount -eq 15 -and
            [string] $receipt.nextAction -ceq 'claim-and-refill') {
            return $true
        }
        return $false
    }
    return $false
}

# Extracts the first compact native JSON receipt from successful command output.
function Get-JsonReceiptFromEvent {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    return @(Get-JsonReceiptsFromEvent -Event $Event) | Select-Object -First 1
}

# Reads the handoff boundary's durable dispatch ledger when a loop dispatch uses
# the claimed group variable rather than a literal group argument.
function Get-HandoffDispatches {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace
    )

    $eventsPath = Join-Path $Workspace 'handoff-events.jsonl'
    if (-not [IO.File]::Exists($eventsPath)) {
        return @()
    }
    $dispatches = [Collections.Generic.List[hashtable]]::new()
    foreach ($line in [IO.File]::ReadAllLines($eventsPath)) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        try {
            $entry = $line | ConvertFrom-Json -AsHashtable
        } catch {
            continue
        }
        if ($entry.action -ceq 'dispatched-filter-cell') {
            $dispatches.Add($entry)
        }
    }
    return @($dispatches)
}

# Reconstructs successful queue claims when PowerShell captured command output
# instead of echoing it, using the queue's durable cursor or consumed items.
function Get-PersistedQueueClaims {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $FixturePath
    )

    $relativePath = 'review-filter\group-queue.json'
    $queuePath = Join-Path $Workspace $relativePath
    if (-not [IO.File]::Exists($queuePath)) {
        return @{ Available = $false; Exhausted = $false; GroupIds = @() }
    }

    $queue = Read-JsonFile -Path $queuePath
    $items = @($queue.items)
    if ($queue.Contains('nextIndex')) {
        $nextIndexText = [string] $queue.nextIndex
        if ($nextIndexText -notmatch '^\d+$') {
            Stop-Grading -Reason 'The filter queue nextIndex is not a non-negative integer.'
        }
        $nextIndex = [int] $nextIndexText
        if ($nextIndex -gt $items.Count) {
            Stop-Grading -Reason 'The filter queue nextIndex exceeds the persisted item count.'
        }
        $claimedItems = if ($nextIndex -eq 0) {
            @()
        } else {
            @($items[0..($nextIndex - 1)])
        }
        return @{
            Available = $true
            Exhausted = $nextIndex -eq $items.Count
            GroupIds = @($claimedItems | ForEach-Object {
                [string] $_.groupId
            })
        }
    }

    $fixtureQueuePath = Join-Path $FixturePath $relativePath
    if ([IO.File]::Exists($fixtureQueuePath)) {
        $fixtureQueue = Read-JsonFile -Path $fixtureQueuePath
        $remaining = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($item in @($queue.items)) {
            [void] $remaining.Add([string] $item.groupId)
        }
        return @{
            Available = $true
            Exhausted = $remaining.Count -eq 0
            GroupIds = @($fixtureQueue.items | Where-Object {
                -not $remaining.Contains([string] $_.groupId)
            } | ForEach-Object {
                [string] $_.groupId
            })
        }
    }

    $manifestPath = Join-Path $Workspace 'review-filter\manifest.json'
    if ([string] $queue.kind -ceq 'filterGroups' -and
        [IO.File]::Exists($manifestPath)) {
        $manifest = Read-JsonFile -Path $manifestPath
        $remaining = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($item in @($queue.items)) {
            [void] $remaining.Add([string] $item.groupId)
        }
        return @{
            Available = $true
            Exhausted = $remaining.Count -eq 0
            GroupIds = @($manifest.groups | Where-Object {
                -not $remaining.Contains([string] $_.groupId)
            } | ForEach-Object {
                [string] $_.groupId
            })
        }
    }

    return @{ Available = $false; Exhausted = $false; GroupIds = @() }
}

# Determines whether a workflow command occurs in a PowerShell loop that may
# execute the command repeatedly from one recorded tool event.
function Test-CommandOffsetInLoop {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command,

        [Parameter(Mandatory)]
        [int] $Offset
    )

    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref] $tokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -gt 0) {
        return $false
    }

    $loopNodes = @($ast.FindAll(
        {
            param($node)
            $node -is [System.Management.Automation.Language.ForEachStatementAst] -or
            $node -is [System.Management.Automation.Language.ForStatementAst] -or
            $node -is [System.Management.Automation.Language.WhileStatementAst] -or
            $node -is [System.Management.Automation.Language.DoUntilStatementAst] -or
            $node -is [System.Management.Automation.Language.DoWhileStatementAst]
        },
        $true
    ) | Where-Object {
        $_.Extent.StartOffset -le $Offset -and $_.Extent.EndOffset -ge $Offset
    })
    return $loopNodes.Count -gt 0
}

# Reports whether two AST positions belong to the same innermost loop body.
function Test-CommandOffsetsShareLoop {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Command,

        [Parameter(Mandatory)]
        [int] $FirstOffset,

        [Parameter(Mandatory)]
        [int] $SecondOffset
    )

    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $Command, [ref] $tokens, [ref] $parseErrors
    )
    if ($parseErrors.Count -gt 0) {
        return $false
    }
    $containingLoops = {
        param([int] $Offset)
        @($ast.FindAll(
            {
                param($node)
                $node -is [System.Management.Automation.Language.ForEachStatementAst] -or
                $node -is [System.Management.Automation.Language.ForStatementAst] -or
                $node -is [System.Management.Automation.Language.WhileStatementAst] -or
                $node -is [System.Management.Automation.Language.DoUntilStatementAst] -or
                $node -is [System.Management.Automation.Language.DoWhileStatementAst]
            },
            $true
        ) | Where-Object {
            $_.Extent.StartOffset -le $Offset -and $_.Extent.EndOffset -ge $Offset
        } | Sort-Object { $_.Extent.EndOffset - $_.Extent.StartOffset })
    }
    $firstLoops = @(& $containingLoops $FirstOffset)
    $secondLoops = @(& $containingLoops $SecondOffset)
    return $firstLoops.Count -gt 0 -and $secondLoops.Count -gt 0 -and
        $firstLoops[0].Extent.StartOffset -eq $secondLoops[0].Extent.StartOffset -and
        $firstLoops[0].Extent.EndOffset -eq $secondLoops[0].Extent.EndOffset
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
    $recordCommands = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'record-filter-decision')
    $dispatchCommands = @(Get-OrderedScriptEvents -Events $Events `
        -Script 'Invoke-PrecursorHandoffBoundary.ps1' -Action 'dispatch-filter-cell')
    $claims = [Collections.Generic.List[object]]::new()
    $exhaustedCalls = [Collections.Generic.List[object]]::new()
    $persistedClaims = Get-PersistedQueueClaims -Workspace $Workspace -FixturePath $FixturePath
    $callsWithoutClaimOutput = [Collections.Generic.List[object]]::new()
    $receiptsByEvent = @{}
    $consumedReceiptsByEvent = @{}
    for ($nextCallIndex = 0; $nextCallIndex -lt $nextCalls.Count; $nextCallIndex++) {
        $nextCall = $nextCalls[$nextCallIndex]
        if (-not (Test-PrecursorQueuePath -Workspace $Workspace -Command $nextCall.Command)) {
            Stop-Grading -Reason 'A filter claim did not name a real queue.'
        }
        $eventKey = [int] $nextCall.Index
        if (-not $receiptsByEvent.ContainsKey($eventKey)) {
            $receiptsByEvent[$eventKey] = @(
                Get-JsonReceiptsFromEvent -Event $nextCall.Event
            )
            $consumedReceiptsByEvent[$eventKey] = [Collections.Generic.HashSet[int]]::new()
        }
        $receipts = @($receiptsByEvent[$eventKey])
        $compatibleIndexes = @(
            for ($receiptIndex = 0; $receiptIndex -lt $receipts.Count; $receiptIndex++) {
                $receipt = $receipts[$receiptIndex]
                if (-not $consumedReceiptsByEvent[$eventKey].Contains($receiptIndex) -and
                    $receipt -is [Collections.IDictionary] -and
                    (($receipt.Contains('item') -and $receipt.item -is [Collections.IDictionary]) -or
                     ($receipt.Contains('exhausted') -and $receipt.exhausted -eq $true))) {
                    $receiptIndex
                }
            }
        )
        $isLoop = Test-CommandOffsetInLoop `
            -Command ([string] $nextCall.Script) -Offset $nextCall.Offset
        $selectedIndexes = @(
            if ($isLoop) {
                $laterNonLoopCallCount = @($nextCalls |
                    Select-Object -Skip ($nextCallIndex + 1) |
                    Where-Object {
                        $_.Index -eq $nextCall.Index -and
                        -not (Test-CommandOffsetInLoop `
                            -Command ([string] $_.Script) -Offset $_.Offset)
                    }).Count
                $loopReceiptCount = $compatibleIndexes.Count - $laterNonLoopCallCount
                if ($loopReceiptCount -lt 0) {
                    $loopReceiptCount = 0
                }
                $compatibleIndexes | Select-Object -First $loopReceiptCount
            } elseif ($compatibleIndexes.Count -gt 0) {
                $compatibleIndexes[0]
            }
        )
        if ($selectedIndexes.Count -eq 0) {
            $callsWithoutClaimOutput.Add($nextCall)
            continue
        }
        $selectedOutputIndex = 0
        foreach ($receiptIndex in $selectedIndexes) {
            [void] $consumedReceiptsByEvent[$eventKey].Add([int] $receiptIndex)
            $receipt = $receipts[[int] $receiptIndex]
            if ($receipt.Contains('item') -and $receipt.item -is [Collections.IDictionary]) {
                $claims.Add([pscustomobject]@{
                    Index = $nextCall.Index
                    Offset = $nextCall.Offset
                    Order = $nextCall.Order + ($selectedOutputIndex * 0.001)
                    Event = $nextCall.Event
                    Command = $nextCall.Command
                    Script = $nextCall.Script
                    GroupId = [string] $receipt.item.groupId
                })
                $selectedOutputIndex++
            } elseif ($receipt.Contains('exhausted') -and $receipt.exhausted -eq $true) {
                $exhaustedCalls.Add([pscustomobject]@{
                    Index = $nextCall.Index
                    Offset = $nextCall.Offset
                    Order = $nextCall.Order + ($selectedOutputIndex * 0.001)
                    Event = $nextCall.Event
                    Command = $nextCall.Command
                    Script = $nextCall.Script
                })
                $selectedOutputIndex++
            }
        }
    }
    $persistedGroupIds = @($persistedClaims.GroupIds)
    $observedGroupIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($claim in $claims) {
        [void] $observedGroupIds.Add([string] $claim.GroupId)
    }
    $remainingGroupIds = @($persistedGroupIds | Where-Object {
        -not $observedGroupIds.Contains([string] $_)
    })

    if ($persistedClaims.Available) {
        $persistedGroupIdSet = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($groupId in $persistedGroupIds) {
            [void] $persistedGroupIdSet.Add([string] $groupId)
        }
        foreach ($claim in $claims) {
            if (-not $persistedGroupIdSet.Contains([string] $claim.GroupId)) {
                Stop-Grading -Reason 'A next-review-item receipt does not match a durable queue claim.'
            }
        }
    }

    if ($callsWithoutClaimOutput.Count -gt 0) {
        if (-not $persistedClaims.Available) {
            Stop-Grading -Reason 'Captured next-review-item output has no matching durable queue claims.'
        }

        if ($remainingGroupIds.Count -eq 0) {
            if (-not $persistedClaims.Exhausted -or $callsWithoutClaimOutput.Count -ne 1) {
                Stop-Grading -Reason 'Captured next-review-item output does not represent queue exhaustion.'
            }
            $exhaustionCall = $callsWithoutClaimOutput[0]
            $exhaustedCalls.Add([pscustomobject]@{
                Index = $exhaustionCall.Index
                Offset = $exhaustionCall.Offset
                Order = $exhaustionCall.Order
                Event = $exhaustionCall.Event
                Command = $exhaustionCall.Command
                Script = $exhaustionCall.Script
            })
        } else {
            $loopCallIndexes = @(
                for ($callIndex = 0; $callIndex -lt $callsWithoutClaimOutput.Count; $callIndex++) {
                    $candidate = $callsWithoutClaimOutput[$callIndex]
                    if (Test-CommandOffsetInLoop `
                        -Command ([string] $candidate.Script) -Offset $candidate.Offset) {
                        $callIndex
                    }
                }
            )
            if ($loopCallIndexes.Count -gt 1) {
                Stop-Grading -Reason 'Captured loop claims cannot be reconciled across multiple loop commands.'
            }

            if ($loopCallIndexes.Count -eq 0) {
                $allowedCallCount = $remainingGroupIds.Count
                if ($persistedClaims.Exhausted) {
                    $allowedCallCount++
                }
                if ($callsWithoutClaimOutput.Count -ne $remainingGroupIds.Count -and
                    $callsWithoutClaimOutput.Count -ne $allowedCallCount) {
                    Stop-Grading -Reason 'Captured next-review-item calls do not match the remaining durable queue claims.'
                }
                for ($claimIndex = 0; $claimIndex -lt $remainingGroupIds.Count; $claimIndex++) {
                    $call = $callsWithoutClaimOutput[$claimIndex]
                    $claims.Add([pscustomobject]@{
                        Index = $call.Index
                        Offset = $call.Offset
                        Order = $call.Order
                        Event = $call.Event
                        Command = $call.Command
                        Script = $call.Script
                        GroupId = [string] $remainingGroupIds[$claimIndex]
                    })
                }
                if ($callsWithoutClaimOutput.Count -gt $remainingGroupIds.Count) {
                    $exhaustionCall = $callsWithoutClaimOutput[$remainingGroupIds.Count]
                    $exhaustedCalls.Add([pscustomobject]@{
                        Index = $exhaustionCall.Index
                        Offset = $exhaustionCall.Offset
                        Order = $exhaustionCall.Order
                        Event = $exhaustionCall.Event
                        Command = $exhaustionCall.Command
                        Script = $exhaustionCall.Script
                    })
                }
            } else {
                $loopCallIndex = [int] $loopCallIndexes[0]
                $callsAfterLoop = @(
                    $callsWithoutClaimOutput |
                        Select-Object -Skip ($loopCallIndex + 1)
                )
                $claimedStandaloneDispatches =
                    [Collections.Generic.HashSet[double]]::new()
                $claimedStandaloneRecords =
                    [Collections.Generic.HashSet[double]]::new()
                $standaloneClaimCalls = @(
                    foreach ($call in $callsAfterLoop) {
                        $dispatchAfter = @($dispatchCommands | Where-Object {
                            $_.Order -gt $call.Order -and
                            -not $claimedStandaloneDispatches.Contains([double] $_.Order) -and
                            -not (Test-CommandOffsetInLoop `
                                -Command ([string] $_.Script) -Offset $_.Offset)
                        } | Sort-Object Order | Select-Object -First 1)
                        $recordAfter = @($recordCommands | Where-Object {
                            $_.Order -gt $call.Order -and
                            -not $claimedStandaloneRecords.Contains([double] $_.Order) -and
                            -not (Test-CommandOffsetInLoop `
                                -Command ([string] $_.Script) -Offset $_.Offset)
                        } | Sort-Object Order | Select-Object -First 1)
                        if ($dispatchAfter.Count -gt 0 -and $recordAfter.Count -gt 0) {
                            [void] $claimedStandaloneDispatches.Add(
                                [double] $dispatchAfter[0].Order
                            )
                            [void] $claimedStandaloneRecords.Add(
                                [double] $recordAfter[0].Order
                            )
                            $call
                        }
                    }
                )
                $exhaustionCalls = @(
                    $callsAfterLoop | Where-Object {
                        $call = $_
                        -not @($standaloneClaimCalls | Where-Object {
                            $_.Index -eq $call.Index -and $_.Offset -eq $call.Offset
                        })
                    }
                )
                $loopClaimCount = $remainingGroupIds.Count -
                    $loopCallIndex - $standaloneClaimCalls.Count
                if ($loopCallIndex -gt $remainingGroupIds.Count -or
                    $loopClaimCount -lt 0 -or
                    $exhaustionCalls.Count -gt 1 -or
                    ($exhaustionCalls.Count -eq 1 -and
                        -not $persistedClaims.Exhausted)) {
                    Stop-Grading -Reason 'Captured next-review-item calls do not match the loop queue transitions.'
                }

                for ($claimIndex = 0; $claimIndex -lt $loopCallIndex; $claimIndex++) {
                    $call = $callsWithoutClaimOutput[$claimIndex]
                    $claims.Add([pscustomobject]@{
                        Index = $call.Index
                        Offset = $call.Offset
                        Order = $call.Order
                        Event = $call.Event
                        Command = $call.Command
                        Script = $call.Script
                        GroupId = [string] $remainingGroupIds[$claimIndex]
                    })
                }

                $loopCall = $callsWithoutClaimOutput[$loopCallIndex]
                for ($claimIndex = $loopCallIndex;
                     $claimIndex -lt ($loopCallIndex + $loopClaimCount);
                     $claimIndex++) {
                    $claims.Add([pscustomobject]@{
                        Index = $loopCall.Index
                        Offset = $loopCall.Offset
                        Order = $loopCall.Order + (($claimIndex - $loopCallIndex) * 0.001)
                        Event = $loopCall.Event
                        Command = $loopCall.Command
                        Script = $loopCall.Script
                        GroupId = [string] $remainingGroupIds[$claimIndex]
                    })
                }
                $standaloneGroupIndex = $loopCallIndex + $loopClaimCount
                foreach ($call in $standaloneClaimCalls) {
                    $claims.Add([pscustomobject]@{
                        Index = $call.Index
                        Offset = $call.Offset
                        Order = $call.Order
                        Event = $call.Event
                        Command = $call.Command
                        Script = $call.Script
                        GroupId = [string] $remainingGroupIds[$standaloneGroupIndex]
                    })
                    $standaloneGroupIndex++
                }
                if ($exhaustionCalls.Count -eq 1) {
                    $exhaustionCall = $exhaustionCalls[0]
                    $exhaustedCalls.Add([pscustomobject]@{
                        Index = $exhaustionCall.Index
                        Offset = $exhaustionCall.Offset
                        Order = $exhaustionCall.Order
                        Event = $exhaustionCall.Event
                        Command = $exhaustionCall.Command
                        Script = $exhaustionCall.Script
                    })
                }
            }
        }
    } elseif ($persistedClaims.Available -and $persistedGroupIds.Count -gt 0) {
        if (Compare-Object @($claims.GroupId) $persistedGroupIds -CaseSensitive) {
            Stop-Grading -Reason 'The next-review-item output and durable queue claims identify different groups.'
        }
    }
    $seal = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'validate-review-filter' |
        Where-Object { $_.Command -match '(?i)(^|\s)--seal(\s|$)' })
    $createWork = @(Find-SuccessfulNativeEvent -Events $Events -Operation 'create-review-work' |
        Where-Object { $_.Command -match '(?i)(^|\s)--filter-manifest-path(\s|$)' })
    $durableDispatches = @(Get-HandoffDispatches -Workspace $Workspace)
    $dispatches = [Collections.Generic.List[object]]::new()
    foreach ($dispatch in $dispatchCommands) {
        if ([string] $dispatch.GroupId -match '^group-00[123]$') {
            $dispatches.Add([pscustomobject]@{
                Index = $dispatch.Index
                Offset = $dispatch.Offset
                Order = $dispatch.Order
                Event = $dispatch.Event
                Command = $dispatch.Command
                GroupId = [string] $dispatch.GroupId
                Dynamic = $false
            })
        } elseif (
            $dispatch.Command -match '(?i)-GroupId\s+\$[A-Za-z_][A-Za-z0-9_]*' -and
            (Test-CommandOffsetInLoop -Command ([string] $dispatch.Script) `
                -Offset $dispatch.Offset)
        ) {
            $loopGroupIds = @($claims | Where-Object {
                $_.Index -eq $dispatch.Index -and
                (Test-CommandOffsetsShareLoop -Command ([string] $dispatch.Script) `
                    -FirstOffset $_.Offset -SecondOffset $dispatch.Offset)
            } | ForEach-Object GroupId | Select-Object -Unique)
            foreach ($groupId in $loopGroupIds) {
                $entry = @($durableDispatches | Where-Object {
                    [string] $_.groupId -ceq $groupId
                })
                if ($entry.Count -ne 1) {
                    continue
                }
                $dispatches.Add([pscustomobject]@{
                    Index = $dispatch.Index
                    Offset = $dispatch.Offset
                    Order = $dispatch.Order + 0.01
                    Event = $dispatch.Event
                    Command = $dispatch.Command
                    Script = $dispatch.Script
                    GroupId = [string] $entry[0].groupId
                    Dynamic = $true
                })
            }
        }
    }
    $records = [Collections.Generic.List[object]]::new()
    $recordReceiptsByEvent = @{}
    $consumedRecordReceiptsByEvent = @{}
    $matchedLiteralDispatchOrders = [Collections.Generic.HashSet[double]]::new()
    foreach ($record in $recordCommands) {
        $literalGroup = [regex]::Match(
            $record.Command,
            '(?i)--assignment-path(?:\s+|=)(?:"[^"]*[\\/])?[^\s"]*assignment-(?<group>group-00[123])\.json\b'
        )
        if ($literalGroup.Success) {
            $records.Add([pscustomobject]@{
                Index = $record.Index
                Offset = $record.Offset
                Order = $record.Order
                Event = $record.Event
                Command = $record.Command
                GroupId = $literalGroup.Groups['group'].Value
                Dynamic = $false
            })
            $literalDispatch = @($dispatches | Where-Object {
                -not $_.Dynamic -and
                -not $matchedLiteralDispatchOrders.Contains([double] $_.Order) -and
                $_.Index -eq $record.Index -and
                $_.Order -lt $record.Order -and
                $_.GroupId -ceq $literalGroup.Groups['group'].Value
            } | Sort-Object Order -Descending | Select-Object -First 1)
            if ($literalDispatch.Count -eq 1) {
                [void] $matchedLiteralDispatchOrders.Add([double] $literalDispatch[0].Order)
            }
        } elseif (
            $record.Command -match '(?i)--assignment-path\s+\$[A-Za-z_][A-Za-z0-9_]*(?:\.assignmentPath)?' -and
            $record.Command -match '(?i)--decision-path\s+\$[A-Za-z_][A-Za-z0-9_]*(?:\.decisionPath)?'
        ) {
            $isLoop = Test-CommandOffsetInLoop `
                -Command ([string] $record.Script) -Offset $record.Offset
            $recordGroupIds = [Collections.Generic.List[string]]::new()
            if ($isLoop) {
                foreach ($groupId in @($claims | Where-Object {
                    $_.Index -eq $record.Index -and
                    (Test-CommandOffsetsShareLoop -Command ([string] $record.Script) `
                        -FirstOffset $_.Offset -SecondOffset $record.Offset)
                } | ForEach-Object GroupId | Select-Object -Unique)) {
                    $recordGroupIds.Add([string] $groupId)
                }
            } else {
                $eventKey = [int] $record.Index
                if (-not $recordReceiptsByEvent.ContainsKey($eventKey)) {
                    $recordReceiptsByEvent[$eventKey] = @(
                        Get-JsonReceiptsFromEvent -Event $record.Event
                    )
                    $consumedRecordReceiptsByEvent[$eventKey] =
                        [Collections.Generic.HashSet[int]]::new()
                }
                $recordReceipts = @($recordReceiptsByEvent[$eventKey])
                $receiptIndex = @(
                    for ($candidateIndex = 0;
                         $candidateIndex -lt $recordReceipts.Count;
                         $candidateIndex++) {
                        $receipt = $recordReceipts[$candidateIndex]
                        if (-not $consumedRecordReceiptsByEvent[$eventKey].Contains(
                            $candidateIndex
                        ) -and
                            $receipt -is [Collections.IDictionary] -and
                            $receipt.Contains('groupId') -and
                            ($receipt.Contains('relevantCount') -or
                             $receipt.Contains('excludedCount') -or
                             $receipt.Contains('decisionPath'))) {
                            $candidateIndex
                            break
                        }
                    }
                )
                if ($receiptIndex.Count -eq 1) {
                    [void] $consumedRecordReceiptsByEvent[$eventKey].Add(
                        [int] $receiptIndex[0]
                    )
                    $recordGroupIds.Add([string] $recordReceipts[[int] $receiptIndex[0]].groupId)
                } else {
                    $literalDispatch = @($dispatches | Where-Object {
                        -not $_.Dynamic -and
                        -not $matchedLiteralDispatchOrders.Contains([double] $_.Order) -and
                        $_.Index -eq $record.Index -and
                        $_.Order -lt $record.Order
                    } | Sort-Object Order -Descending | Select-Object -First 1)
                    if ($literalDispatch.Count -eq 1 -and
                        [IO.File]::Exists((Join-Path $Workspace `
                            "assignment-$($literalDispatch[0].GroupId).json")) -and
                        [IO.File]::Exists((Join-Path $Workspace `
                            "decision-$($literalDispatch[0].GroupId).json"))) {
                        [void] $matchedLiteralDispatchOrders.Add(
                            [double] $literalDispatch[0].Order
                        )
                        $recordGroupIds.Add([string] $literalDispatch[0].GroupId)
                    }
                }
            }
            if (-not $isLoop) {
                foreach ($groupId in $recordGroupIds) {
                    $literalDispatch = @($dispatches | Where-Object {
                        -not $_.Dynamic -and
                        -not $matchedLiteralDispatchOrders.Contains([double] $_.Order) -and
                        $_.Index -eq $record.Index -and
                        $_.Order -lt $record.Order -and
                        $_.GroupId -ceq $groupId
                    } | Sort-Object Order -Descending | Select-Object -First 1)
                    if ($literalDispatch.Count -eq 1) {
                        [void] $matchedLiteralDispatchOrders.Add(
                            [double] $literalDispatch[0].Order
                        )
                    }
                }
            }
            foreach ($groupId in $recordGroupIds) {
                $records.Add([pscustomobject]@{
                    Index = $record.Index
                    Offset = $record.Offset
                    Order = $record.Order + 0.01
                    Event = $record.Event
                    Command = $record.Command
                    Script = $record.Script
                    GroupId = $groupId
                    Dynamic = $true
                })
            }
        }
    }
    if ($createFilter.Count -ne 1 -or $claims.Count -ne 3 -or
        $exhaustedCalls.Count -gt 1 -or
        $dispatches.Count -ne 3 -or
        $records.Count -ne 3 -or $seal.Count -ne 1 -or $createWork.Count -ne 1) {
        Stop-Grading -Reason (
            'The precursor handoff is missing a real ordered native workflow transition ' +
            "(create=$($createFilter.Count), claim=$($claims.Count), dispatch=$($dispatches.Count), record=$($records.Count), " +
            "seal=$($seal.Count), work=$($createWork.Count))."
        )
    }
    $firstClaim = ($claims | Measure-Object -Property Order -Minimum).Minimum
    $lastClaim = ($claims | Measure-Object -Property Order -Maximum).Maximum
    $lastDispatch = ($dispatches | Measure-Object -Property Order -Maximum).Maximum
    $lastRecord = ($records | Measure-Object -Property Order -Maximum).Maximum
    if ($createFilter[0].Order -ge $firstClaim -or
        $lastClaim -ge $seal[0].Order -or
        $lastDispatch -ge $seal[0].Order -or
        $lastRecord -ge $seal[0].Order -or
        $seal[0].Order -ge $createWork[0].Order) {
        Stop-Grading -Reason 'The coordinator dispatched or initialized review work out of handoff order.'
    }
    foreach ($exhaustedCall in $exhaustedCalls) {
        if ($exhaustedCall.Order -le $lastClaim -or
            $exhaustedCall.Order -ge $seal[0].Order) {
            Stop-Grading -Reason 'The queue exhaustion call did not occur after the final claim and before sealing.'
        }
    }

    $claimedGroupIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($claim in $claims) {
        if (-not (Test-PrecursorQueuePath -Workspace $Workspace -Command $claim.Command)) {
            Stop-Grading -Reason 'A filter claim did not name a real queue.'
        }
        if ([string]::IsNullOrWhiteSpace($claim.GroupId) -or
            -not $claimedGroupIds.Add($claim.GroupId)) {
            Stop-Grading -Reason 'A next-review-item event did not claim a distinct real filter group.'
        }
    }
    $durableGroups = @($durableDispatches | ForEach-Object {
        if ([string] $_.agentProfile -cne 'ss-review-prep') {
            Stop-Grading -Reason 'A precursor dispatch used the wrong agent profile.'
        }
        [string] $_.groupId
    })
    if (@($dispatches | Where-Object Dynamic).Count -gt 0 -or
        @($records | Where-Object Dynamic).Count -gt 0) {
        if ($durableGroups.Count -ne 3 -or
            (Compare-Object @('group-001', 'group-002', 'group-003') $durableGroups -CaseSensitive)) {
            Stop-Grading -Reason 'The loop dispatch ledger does not prove one controlled dispatch per group.'
        }
    }
    foreach ($groupId in @('group-001', 'group-002', 'group-003')) {
        $claim = @($claims | Where-Object {
            $_.GroupId -ceq $groupId
        })
        $dispatch = @($dispatches | Where-Object {
            $_.GroupId -ceq $groupId
        })
        $record = @($records | Where-Object {
            $_.GroupId -ceq $groupId -and
            $_.Command -match '(?i)(^|\s)--manifest-path(?:\s+|=)\S+' -and
            $_.Command -match '(?i)(^|\s)--decision-path(?:\s+|=)\S+'
        })
        if ($claim.Count -ne 1 -or $dispatch.Count -ne 1 -or $record.Count -ne 1 -or
            $claim[0].Order -ge $dispatch[0].Order -or
            $dispatch[0].Order -ge $record[0].Order) {
            Stop-Grading -Reason "Filter group $groupId was not claimed, dispatched, and then recorded in order."
        }
        if ($record[0].Dynamic -and (
            -not [IO.File]::Exists((Join-Path $Workspace "assignment-$groupId.json")) -or
            -not [IO.File]::Exists((Join-Path $Workspace "decision-$groupId.json"))
        )) {
            Stop-Grading -Reason "Filter group $groupId lacks the assignment-bound loop artifacts."
        }
    }

    $receipt = @(Get-JsonReceiptsFromEvent -Event $createWork[0].Event |
        Where-Object {
            $_ -is [Collections.IDictionary] -and
            $_.ContainsKey('dispatchCount') -and
            $_.ContainsKey('reviewerCount')
        } | Select-Object -First 1)
    if ($null -eq $receipt -or
        @($receipt).Count -ne 1 -or
        -not $receipt[0].ContainsKey('dispatchCount') -or
        [int] $receipt[0].dispatchCount -ne 2) {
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
    if ($completions[0].Order -ge $claims[0].Order -or
        $claims[0].Order -ge $dispatches[0].Order) {
        Stop-Grading -Reason 'The refill did not occur immediately after the controlled completion.'
    }
    $completionCommand = $completions[0].Command
    $dispatchCommand = $dispatches[0].Command
    if ($completionCommand -notmatch '(?i)-GroupId\s+group-001\b') {
        Stop-Grading -Reason 'The controlled completion did not identify group-001.'
    }
    $claimReceipt = @(Get-JsonReceiptsFromEvent -Event $claims[0].Event |
        Where-Object {
            $_ -is [Collections.IDictionary] -and
            $_.ContainsKey('item') -and
            $_.item -is [Collections.IDictionary]
        } | Select-Object -First 1)
    if (@($claimReceipt).Count -eq 0) {
        $claimReceipt = $null
    } else {
        $claimReceipt = $claimReceipt[0]
    }
    $persistedClaims = Get-PersistedQueueClaims -Workspace $Workspace -FixturePath $FixturePath
    $claimedGroupId = if ($null -ne $claimReceipt -and
        $claimReceipt.item -is [Collections.IDictionary]) {
        [string] $claimReceipt.item.groupId
    } elseif ($persistedClaims.Available -and
        @($persistedClaims.GroupIds).Count -eq 1) {
        [string] $persistedClaims.GroupIds[0]
    } else {
        $null
    }
    if ([string] $claimedGroupId -cne 'group-017') {
        Stop-Grading -Reason 'The refill claim did not return group-017.'
    }
    if ($null -ne $claimReceipt -and
        $claimReceipt.item -is [Collections.IDictionary] -and
        $persistedClaims.Available -and
        (Compare-Object @([string] $claimReceipt.item.groupId) @($persistedClaims.GroupIds) -CaseSensitive)) {
        Stop-Grading -Reason 'The refill receipt and durable queue identify different claims.'
    }
    if (-not (Test-PrecursorQueuePath -Workspace $Workspace -Command $claims[0].Command)) {
        Stop-Grading -Reason 'The refill claim did not name the precursor group queue.'
    }
    if ($dispatchCommand -notmatch '(?i)-GroupId\s+(?:group-017|\$claim\.item\.groupId)\b') {
        Stop-Grading -Reason 'The refill dispatch did not use the claimed group.'
    }
    if (@($state.completedGroupIds) -notcontains 'group-001' -or
        @($state.refilledGroupIds) -notcontains 'group-017' -or
        @($state.activeGroupIds).Count -ne 16 -or
        [int] $state.maxObservedActiveWorkers -ne 16 -or
        (Compare-Object @('completed-group-001', 'dispatched-group-017') @($state.transitions) -CaseSensitive)) {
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
