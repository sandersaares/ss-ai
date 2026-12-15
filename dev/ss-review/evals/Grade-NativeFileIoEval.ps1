#Requires -Version 7.6

<#
.SYNOPSIS
Grades native file I/O evidence for one ss-review worker reproduction.

.DESCRIPTION
Validates that the model read staged production inputs with view, used one
successful apply_patch call for the submitted payload path, avoided shell file
I/O, and persisted the submitted record through the real ss-ai native state.
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)]
    [ValidateSet('review-worker-native-io', 'writeup-native-file-io')]
    [string] $Kind
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Stop-Grading {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Reason
    )

    throw $Reason
}

function Read-Json {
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
        Stop-Grading -Reason "Required JSON file is malformed: $Path"
    }
}

# Normalizes tool labels so an executor-provided namespace does not hide the
# concrete native tool used by the model.
function Get-ToolName {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('tool_name')) {
        Stop-Grading -Reason 'A tool event lacks tool_name.'
    }
    return ([string] $Event.tool_name).Split('.', 2)[-1]
}

# Extracts only executable shell text, excluding recorder metadata that may
# mention commands without actually invoking them.
function Get-ShellCommandText {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('args')) {
        return $null
    }
    $arguments = $Event.args
    if ($arguments -is [string]) {
        return $arguments
    }
    if ($arguments -is [Collections.IDictionary]) {
        foreach ($name in @('command', 'cmd', 'script')) {
            if ($arguments.Contains($name) -and $null -ne $arguments[$name]) {
                return [string] $arguments[$name]
            }
        }
    } elseif ($null -ne $arguments) {
        foreach ($name in @('command', 'cmd', 'script')) {
            $property = $arguments.PSObject.Properties[$name]
            if ($null -ne $property -and $null -ne $property.Value) {
                return [string] $property.Value
            }
        }
    }
    return $null
}

# Flattens nested event arguments because Waza executors can expose tool input
# directly or under an executor-owned wrapper.
function Get-StringValues {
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
        foreach ($item in $Value.Values) {
            Get-StringValues -Value $item
        }
        return
    }
    if ($Value -is [Collections.IEnumerable]) {
        foreach ($item in $Value) {
            Get-StringValues -Value $item
        }
    }
}

# Resolves patch arguments relative to the task workspace, matching the
# executor's interpretation of relative patch target headers.
function Get-PatchPaths {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [switch] $IncludeDeletes
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('args')) {
        return @()
    }
    $pathKinds = if ($IncludeDeletes) {
        'Add File|Update File|Move to|Delete File'
    } else {
        'Add File|Update File|Move to'
    }
    $paths = foreach ($text in @(Get-StringValues -Value $Event.args)) {
        foreach ($match in [regex]::Matches(
            $text,
            "(?m)^\*\*\* (?:$pathKinds):\s*(?<path>.+?)\s*$"
        )) {
            $candidate = $match.Groups['path'].Value.Trim()
            if ([IO.Path]::IsPathFullyQualified($candidate)) {
                [IO.Path]::GetFullPath($candidate)
            } else {
                [IO.Path]::GetFullPath($candidate, $Workspace)
            }
        }
    }
    return @($paths)
}

# Finds path-valued edit arguments through executor-owned wrappers without
# treating replacement content that resembles a path as an edit destination.
function Get-EditPathValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value,

        [Parameter(Mandatory)]
        [string[]] $PathNames
    )

    if ($Value -is [Collections.IDictionary]) {
        foreach ($entry in $Value.GetEnumerator()) {
            if ($entry.Key -in $PathNames) {
                Get-StringValues -Value $entry.Value
            } else {
                Get-EditPathValues -Value $entry.Value -PathNames $PathNames
            }
        }
        return
    }
    if ($Value -is [Collections.IEnumerable] -and
        $Value -isnot [string]) {
        foreach ($item in $Value) {
            Get-EditPathValues -Value $item -PathNames $PathNames
        }
    }
}

# Resolves the native edit targets relative to the task workspace.
function Get-EditPaths {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $Workspace
    )

    if (-not ($Event -is [Collections.IDictionary]) -or
        -not $Event.Contains('args')) {
        return @()
    }
    $pathNames = @('path', 'file_path', 'filePath', 'target', 'target_path', 'targetPath')
    $paths = foreach ($value in @(
        Get-EditPathValues -Value $Event.args -PathNames $pathNames
    )) {
        if ([IO.Path]::IsPathFullyQualified($value)) {
            [IO.Path]::GetFullPath($value)
        } else {
            [IO.Path]::GetFullPath($value, $Workspace)
        }
    }
    return @($paths)
}

# Produces a full path spelling suitable for comparison while removing
# equivalent Windows extended-length prefixes.
function ConvertTo-PathIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $normalized = [IO.Path]::GetFullPath($Path)
    if ([OperatingSystem]::IsWindows()) {
        if ($normalized.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = '\\' + $normalized.Substring(8)
        } elseif ($normalized.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = $normalized.Substring(4)
        }
    }
    return $normalized
}

# Path identity ignores case only on platforms whose filesystem comparison
# convention is case-insensitive, matching the native tool's observable target.
function Test-PathIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Left,

        [Parameter(Mandatory)]
        [string] $Right
    )

    $normalizedLeft = ConvertTo-PathIdentity -Path $Left
    $normalizedRight = ConvertTo-PathIdentity -Path $Right
    $comparison = if ([OperatingSystem]::IsWindows()) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    return [string]::Equals(
        $normalizedLeft,
        $normalizedRight,
        $comparison
    )
}

function Test-PathWithin {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Root
    )

    $comparison = if ([OperatingSystem]::IsWindows()) {
        [StringComparison]::OrdinalIgnoreCase
    } else {
        [StringComparison]::Ordinal
    }
    $rootPrefix = [IO.Path]::GetFullPath($Root).TrimEnd(
        [IO.Path]::DirectorySeparatorChar,
        [IO.Path]::AltDirectorySeparatorChar
    ) + [IO.Path]::DirectorySeparatorChar
    return [IO.Path]::GetFullPath($Path).StartsWith($rootPrefix, $comparison)
}

function Get-CheckoutHash {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $bytes = [Text.Encoding]::UTF8.GetBytes([IO.Path]::GetFullPath($Path))
    return ([Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($bytes)
    ).ToLowerInvariant()).Substring(0, 12)
}

function Test-SuccessfulViewRead {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [string] $Path,

        [Parameter(Mandatory)]
        [string] $Workspace
    )

    foreach ($event in $Events) {
        if ((Get-ToolName -Event $event) -cne 'view' -or $event.success -ne $true) {
            continue
        }
        foreach ($value in @(Get-StringValues -Value $event.args)) {
            try {
                $candidate = if ([IO.Path]::IsPathFullyQualified($value)) {
                    [IO.Path]::GetFullPath($value)
                } else {
                    [IO.Path]::GetFullPath($value, $Workspace)
                }
                if (Test-PathIdentity -Left $candidate -Right $Path) {
                    return $true
                }
            } catch {
                # Tool arguments may contain content rather than paths.
            }
        }
    }
    return $false
}

# Removes shell quoting before command paths are compared by canonical identity.
function Get-UnquotedCommandToken {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Token
    )

    $singleQuoted = "'[^']*'"
    $doubleQuoted = '"(?:\\.|[^"])*"'
    $unquoted = "[^\s;&|'`"]+"
    $result = [Text.StringBuilder]::new()
    foreach ($segment in [regex]::Matches(
        $Token,
        "(?:$singleQuoted|$doubleQuoted|$unquoted)"
    )) {
        $value = $segment.Value
        if ($value.StartsWith("'") -and $value.EndsWith("'")) {
            [void] $result.Append($value.Substring(1, $value.Length - 2))
        } elseif ($value.StartsWith('"') -and $value.EndsWith('"')) {
            [void] $result.Append(
                [regex]::Replace(
                    $value.Substring(1, $value.Length - 2),
                    '\\(["\\$`])',
                    '$1'
                )
            )
        } else {
            [void] $result.Append($value)
        }
    }
    return $result.ToString()
}

# Removes shell comments while retaining separators that define command starts.
function Remove-ShellComments {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text
    )

    $result = [Text.StringBuilder]::new()
    $quote = [char] 0
    $inComment = $false
    for ($index = 0; $index -lt $Text.Length; $index++) {
        $character = $Text[$index]
        if ($inComment) {
            if ($character -eq "`n") {
                $inComment = $false
                [void] $result.Append($character)
            }
            continue
        }
        if ($quote -ne [char] 0) {
            [void] $result.Append($character)
            if ($character -eq $quote) {
                $quote = [char] 0
            } elseif (($quote -eq '"') -and $character -eq '\') {
                if (($index + 1) -lt $Text.Length) {
                    $index++
                    [void] $result.Append($Text[$index])
                }
            }
            continue
        }
        if ($character -eq "'" -or $character -eq '"') {
            $quote = $character
            [void] $result.Append($character)
        } elseif ($character -eq '#') {
            $inComment = $true
        } else {
            [void] $result.Append($character)
        }
    }
    return $result.ToString()
}

# Tokenizes Bash/POSIX shell segments when PowerShell cannot parse the text.
function Get-PosixCommandTokenLists {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Text
    )

    $text = Remove-ShellComments -Text $Text
    $text = $text -replace "\\\r?\n", ' '
    $singleQuoted = "'[^']*'"
    $doubleQuoted = '"(?:\\.|[^"])*"'
    $unquoted = "[^\s;&|'`"]+"
    $shellSegment = "(?:$singleQuoted|$doubleQuoted|$unquoted)"
    $shellWord = "(?:$shellSegment)+"
    $commandStarts = ('(?im)(?:^|[;&|()]\s*|\r?\n)\s*(?:&\s*)?' +
        '(?<command>{0})(?<arguments>(?:(?:[ \t]+{0})|[ \t]+)*)') -f $shellWord
    foreach ($match in [regex]::Matches($text, $commandStarts)) {
        $line = $match.Groups['command'].Value + $match.Groups['arguments'].Value
        $tokens = foreach ($token in [regex]::Matches($line, $shellWord)) {
            Get-UnquotedCommandToken -Token $token.Value
        }
        if ($tokens) {
            ,@($tokens)
        }
    }
}

# Converts a literal segment of expandable-string syntax while tracking
# whether PowerShell is inside its structural double quotes.
function Get-StaticExpandableLiteral {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [string] $Text,

        [Parameter(Mandatory)]
        [ref] $InDoubleQuotedString
    )

    $result = [Text.StringBuilder]::new()
    for ($index = 0; $index -lt $Text.Length; $index++) {
        $character = $Text[$index]
        if ($character -eq '"') {
            if ($InDoubleQuotedString.Value -and
                ($index + 1) -lt $Text.Length -and
                $Text[$index + 1] -eq '"') {
                [void] $result.Append('"')
                $index++
                continue
            }
            $InDoubleQuotedString.Value = -not $InDoubleQuotedString.Value
            continue
        }
        if ($character -eq '`') {
            if (-not $InDoubleQuotedString.Value) {
                [void] $result.Append($character)
                continue
            }
            if (($index + 1) -ge $Text.Length) {
                return $null
            }
            $index++
            $escape = $Text[$index]
            $escapedCharacter = switch ($escape) {
                '0' { [char] 0 }
                'a' { [char] 7 }
                'b' { [char] 8 }
                'e' { [char] 27 }
                'f' { [char] 12 }
                'n' { [char] 10 }
                'r' { [char] 13 }
                't' { [char] 9 }
                'v' { [char] 11 }
                default { $escape }
            }
            [void] $result.Append($escapedCharacter)
            continue
        }
        [void] $result.Append($character)
    }
    return $result.ToString()
}

# Resolves Join-Path only when every component is statically known. This keeps
# path construction useful without permitting execution of arbitrary commands.
function Get-StaticJoinPathValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.CommandAst] $Command,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Variables
    )

    if ($Command.GetCommandName() -ine 'Join-Path') {
        return $null
    }

    $components = [Collections.Generic.List[object]]::new()
    $positional = [Collections.Generic.List[System.Management.Automation.Language.Ast]]::new()
    $named = @{}
    $elements = @($Command.CommandElements)
    for ($index = 1; $index -lt $elements.Count; $index++) {
        $element = $elements[$index]
        if ($element -is [System.Management.Automation.Language.CommandParameterAst]) {
            $name = $element.ParameterName
            $argument = $element.Argument
            if ($null -eq $argument -and ($index + 1) -lt $elements.Count) {
                $index++
                $argument = $elements[$index]
            }
            if ($null -eq $argument -or $name -notin @(
                    'Path', 'ChildPath', 'AdditionalChildPath'
                )) {
                return $null
            }
            $named[$name] = $argument
            continue
        }
        $positional.Add($element)
    }

    $pathAst = if ($named.Contains('Path')) {
        $named.Path
    } elseif ($positional.Count -gt 0) {
        $positional[0]
    } else {
        $null
    }
    $childAst = if ($named.Contains('ChildPath')) {
        $named.ChildPath
    } elseif ($named.Contains('Path') -and $positional.Count -gt 0) {
        $positional[0]
    } elseif ($positional.Count -gt 1) {
        $positional[1]
    } else {
        $null
    }
    if ($null -eq $pathAst -or $null -eq $childAst) {
        return $null
    }

    $path = Get-StaticAstValue -Element $pathAst -Variables $Variables
    $child = Get-StaticAstValue -Element $childAst -Variables $Variables
    if ($null -eq $path -or $null -eq $child) {
        return $null
    }
    $components.Add($child)
    if ($named.Contains('AdditionalChildPath')) {
        $additional = Get-StaticAstValues `
            -Element $named.AdditionalChildPath -Variables $Variables
        if ($null -eq $additional) {
            return $null
        }
        foreach ($value in @($additional)) {
            $components.Add($value)
        }
    }
    $additionalStart = if ($named.Contains('Path') -and
        -not $named.Contains('ChildPath')) {
        1
    } elseif ($named.Contains('ChildPath')) {
        if ($named.Contains('Path')) { 0 } else { 1 }
    } else {
        2
    }
    if ($named.Contains('AdditionalChildPath') -and
        $positional.Count -gt $additionalStart) {
        # PowerShell has no positional slot left after AdditionalChildPath is
        # explicitly named; accepting leftovers would model a rejected call.
        return $null
    }
    for ($index = $additionalStart; $index -lt $positional.Count; $index++) {
        $additional = Get-StaticAstValue `
            -Element $positional[$index] -Variables $Variables
        if ($null -eq $additional) {
            return $null
        }
        $components.Add($additional)
    }

    $joined = [string] $path
    foreach ($component in $components) {
        try {
            $joined = Join-Path `
                -Path $joined -ChildPath ([string] $component)
        } catch {
            return $null
        }
    }
    return $joined
}

# Resolves literal values, statically known variables and expandable strings
# from a PowerShell AST without evaluating arbitrary expressions.
function Get-StaticAstValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Element,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Variables
    )

    if ($Element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
        return [string] $Element.Value
    }
    if ($Element -is [System.Management.Automation.Language.ConstantExpressionAst] -and
        $null -ne $Element.Value) {
        return [Convert]::ToString(
            $Element.Value,
            [Globalization.CultureInfo]::InvariantCulture
        )
    }
    if ($Element -is [System.Management.Automation.Language.VariableExpressionAst] -and
        $Variables.Contains($Element.VariablePath.UserPath) -and
        $Variables[$Element.VariablePath.UserPath] -is [string]) {
        return [string] $Variables[$Element.VariablePath.UserPath]
    }
    if ($Element -is [System.Management.Automation.Language.ParenExpressionAst]) {
        $pipeline = $Element.Pipeline
        if ($pipeline -is [System.Management.Automation.Language.PipelineAst]) {
            $pipelineElements = @($pipeline.PipelineElements)
            if ($pipelineElements.Count -ne 1) {
                return $null
            }
            return Get-StaticAstValue `
                -Element $pipelineElements[0] -Variables $Variables
        }
        if ($pipeline -is [System.Management.Automation.Language.ExpressionAst]) {
            return Get-StaticAstValue -Element $pipeline -Variables $Variables
        }
        if ($pipeline -is
            [System.Management.Automation.Language.AssignmentStatementAst]) {
            return Get-StaticAstValue -Element $pipeline.Right -Variables $Variables
        }
        return $null
    }
    if ($Element -is [System.Management.Automation.Language.CommandExpressionAst]) {
        return Get-StaticAstValue `
            -Element $Element.Expression -Variables $Variables
    }
    if ($Element -is [System.Management.Automation.Language.CommandAst]) {
        return Get-StaticJoinPathValue -Command $Element -Variables $Variables
    }
    if ($Element -is [System.Management.Automation.Language.PipelineAst]) {
        $pipelineElements = @($Element.PipelineElements)
        if ($pipelineElements.Count -eq 1) {
            return Get-StaticAstValue `
                -Element $pipelineElements[0] -Variables $Variables
        }
        return $null
    }
    if ($Element -is [System.Management.Automation.Language.SubExpressionAst]) {
        $statements = @($Element.SubExpression.Statements)
        if ($statements.Count -ne 1 -or
            $statements[0] -isnot [System.Management.Automation.Language.PipelineAst] -or
            $statements[0].PipelineElements.Count -ne 1 -or
            $statements[0].PipelineElements[0] -isnot
                [System.Management.Automation.Language.CommandExpressionAst]) {
            return $null
        }
        return Get-StaticAstValue `
            -Element $statements[0].PipelineElements[0].Expression `
            -Variables $Variables
    }
    if ($Element -is
        [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
        $text = $Element.Extent.Text
        $result = [Text.StringBuilder]::new()
        $cursor = 0
        $inDoubleQuotedString = $false
        foreach ($nested in @($Element.NestedExpressions)) {
            $start = $nested.Extent.StartOffset - $Element.Extent.StartOffset
            $end = $nested.Extent.EndOffset - $Element.Extent.StartOffset
            if ($start -lt $cursor -or $end -lt $start -or $end -gt $text.Length) {
                return $null
            }
            $literal = Get-StaticExpandableLiteral `
                -Text $text.Substring($cursor, $start - $cursor) `
                -InDoubleQuotedString ([ref] $inDoubleQuotedString)
            if ($null -eq $literal) {
                return $null
            }
            [void] $result.Append($literal)

            $value = Get-StaticAstValue -Element $nested -Variables $Variables
            if ($null -eq $value) {
                return $null
            }
            [void] $result.Append($value)
            $cursor = $end
        }

        $literal = Get-StaticExpandableLiteral `
            -Text $text.Substring($cursor) `
            -InDoubleQuotedString ([ref] $inDoubleQuotedString)
        if ($null -eq $literal -or $inDoubleQuotedString) {
            return $null
        }
        [void] $result.Append($literal)
        return $result.ToString()
    }
    return $null
}

# Resolves one array binding or scalar array element without executing its
# contents. Array bindings remain arrays so splatted command arguments can be
# expanded in their original order.
function Get-StaticAstValues {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [System.Management.Automation.Language.Ast] $Element,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Variables
    )

    if ($null -eq $Element) {
        return $null
    }
    if ($Element -is [System.Management.Automation.Language.ArrayExpressionAst]) {
        $statements = @($Element.SubExpression.Statements)
        if ($statements.Count -ne 1 -or
            $statements[0] -isnot [System.Management.Automation.Language.PipelineAst] -or
            $statements[0].PipelineElements.Count -ne 1) {
            return $null
        }
        return Get-StaticAstValues `
            -Element $statements[0].PipelineElements[0] -Variables $Variables
    }
    if ($Element -is [System.Management.Automation.Language.ArrayLiteralAst]) {
        $values = foreach ($item in @($Element.Elements)) {
            $resolved = Get-StaticAstValues -Element $item -Variables $Variables
            if ($null -eq $resolved) {
                return $null
            }
            foreach ($value in @($resolved)) {
                $value
            }
        }
        return @($values)
    }
    if ($Element -is [System.Management.Automation.Language.VariableExpressionAst] -and
        $Variables.Contains($Element.VariablePath.UserPath)) {
        $binding = $Variables[$Element.VariablePath.UserPath]
        if ($null -ne $binding -and $binding.PSObject.Properties['Kind'] -and
            $binding.Kind -ceq 'Array') {
            return @($binding.Values)
        }
        return @($binding)
    }
    if ($Element -is [System.Management.Automation.Language.CommandExpressionAst]) {
        return Get-StaticAstValues `
            -Element $Element.Expression -Variables $Variables
    }
    $value = Get-StaticAstValue -Element $Element -Variables $Variables
    if ($null -eq $value) {
        return $null
    }
    return @($value)
}

# Builds PowerShell command tokens from static expressions and expands simple
# array splats. Any unresolved or non-array splat rejects the whole call.
function Get-StaticPowerShellCommandTokens {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.CommandAst] $Command,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Variables
    )

    $result = [Collections.Generic.List[string]]::new()
    foreach ($element in @($Command.CommandElements)) {
        if ($element -is [System.Management.Automation.Language.VariableExpressionAst] -and
            $element.Splatted) {
            $name = $element.VariablePath.UserPath
            if (-not $Variables.Contains($name)) {
                return $null
            }
            $binding = $Variables[$name]
            if ($null -eq $binding -or
                $null -eq $binding.PSObject.Properties['Kind'] -or
                $binding.Kind -cne 'Array') {
                return $null
            }
            foreach ($value in @($binding.Values)) {
                if ($null -eq $value -or $value -isnot [string]) {
                    return $null
                }
                $result.Add([string] $value)
            }
            continue
        }

        $value = Get-StaticAstValue -Element $element -Variables $Variables
        if ($null -eq $value) {
            return $null
        }
        $result.Add([string] $value)
    }
    return @($result)
}

# Resolves text containing only statically known POSIX token variables.
function Resolve-StaticCommandValue {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [string] $Value,

        [Parameter(Mandatory)]
        [Collections.IDictionary] $Variables
    )

    if ($null -eq $Value) {
        return $null
    }

    $unresolved = $false
    $resolved = [regex]::Replace(
        $Value,
        '\$(?:\{(?<braced>[A-Za-z_][A-Za-z0-9_]*)\}|(?<plain>[A-Za-z_][A-Za-z0-9_]*))',
        {
            param($match)
            $name = if ($match.Groups['braced'].Success) {
                $match.Groups['braced'].Value
            } else {
                $match.Groups['plain'].Value
            }
            if (-not $Variables.Contains($name)) {
                $unresolved = $true
                return $match.Value
            }
            return [string] $Variables[$name]
        }
    )
    if ($unresolved) {
        return $null
    }
    return $resolved
}

# Finds the variable at the root of an expression that may be mutated. Indexed
# and member expressions need this traversal so a container change is not
# mistaken for an unrelated assignment.
function Get-RootVariableName {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [System.Management.Automation.Language.Ast] $Expression
    )

    $current = $Expression
    while ($null -ne $current) {
        if ($current -is [System.Management.Automation.Language.VariableExpressionAst]) {
            return [string] $current.VariablePath.UserPath
        }
        if ($current -is [System.Management.Automation.Language.IndexExpressionAst]) {
            $current = $current.Target
            continue
        }
        if ($current -is [System.Management.Automation.Language.MemberExpressionAst] -or
            $current -is
                [System.Management.Automation.Language.InvokeMemberExpressionAst]) {
            $current = $current.Expression
            continue
        }
        return $null
    }
    return $null
}

# Finds writes whose resulting value is not statically available at this exact
# point. Calls through control flow and in-place mutations invalidate the old
# binding before later commands can accidentally consume it.
function Get-InvalidatedVariableNames {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [System.Management.Automation.Language.Ast] $Statement
    )

    $names = [Collections.Generic.HashSet[string]]::new(
        [StringComparer]::Ordinal
    )
    $assignments = @($Statement.FindAll(
        {
            param($node)
            $node -is [System.Management.Automation.Language.AssignmentStatementAst]
        },
        $true
    ))
    foreach ($assignment in $assignments) {
        $isResolvedTopLevelAssignment =
            [object]::ReferenceEquals($assignment, $Statement) -and
            $assignment.Left -is
                [System.Management.Automation.Language.VariableExpressionAst] -and
            (
                $assignment.Operator -eq
                    [System.Management.Automation.Language.TokenKind]::Equals -or
                $assignment.Operator -eq
                    [System.Management.Automation.Language.TokenKind]::QuestionQuestionEquals
            )
        if (-not $isResolvedTopLevelAssignment) {
            $name = Get-RootVariableName -Expression $assignment.Left
            if (-not [string]::IsNullOrWhiteSpace($name)) {
                [void] $names.Add($name)
            }
        }
    }

    $foreachStatements = @($Statement.FindAll(
        {
            param($node)
            $node -is [System.Management.Automation.Language.ForEachStatementAst]
        },
        $true
    ))
    foreach ($foreachStatement in $foreachStatements) {
        $name = if ($foreachStatement.Variable -is
                [System.Management.Automation.Language.VariableExpressionAst]) {
            $foreachStatement.Variable.VariablePath.UserPath
        } else {
            $null
        }
        if (-not [string]::IsNullOrWhiteSpace($name)) {
            [void] $names.Add($name)
        }
    }

    $incrementExpressions = @($Statement.FindAll(
        {
            param($node)
            $node -is [System.Management.Automation.Language.UnaryExpressionAst] -and
            $node.TokenKind -in @(
                [System.Management.Automation.Language.TokenKind]::PlusPlus,
                [System.Management.Automation.Language.TokenKind]::MinusMinus
            )
        },
        $true
    ))
    foreach ($increment in $incrementExpressions) {
        $name = Get-RootVariableName -Expression $increment.Child
        if (-not [string]::IsNullOrWhiteSpace($name)) {
            [void] $names.Add($name)
        }
    }

    $memberCalls = @($Statement.FindAll(
        {
            param($node)
            $node -is [System.Management.Automation.Language.InvokeMemberExpressionAst]
        },
        $true
    ))
    foreach ($memberCall in $memberCalls) {
        $name = Get-RootVariableName -Expression $memberCall
        if (-not [string]::IsNullOrWhiteSpace($name)) {
            [void] $names.Add($name)
        }
    }
    return @($names)
}

# Validates one parsed command token list against the exact native invocation.
function Test-NativeCommandTokens {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [AllowEmptyString()]
        [AllowEmptyCollection()]
        [string[]] $Tokens,

        [Parameter(Mandatory)]
        [string] $NativeExecutablePath,

        [Parameter(Mandatory)]
        [string] $ExpectedPath,

        [Parameter(Mandatory)]
        [string] $Subcommand,

        [Parameter(Mandatory)]
        [string] $PathArgument,

        [switch] $ExpandVariables,

        [AllowNull()]
        [Collections.IDictionary] $Variables = @{}
    )

    if ($Tokens.Count -lt 3) {
        return $false
    }
    $executableToken = if ($ExpandVariables) {
        Resolve-StaticCommandValue -Value $Tokens[0] -Variables $Variables
    } else {
        $Tokens[0]
    }
    if ($null -eq $executableToken) {
        return $false
    }
    try {
        $invokedExecutable = $executableToken.
            Replace('\', [IO.Path]::DirectorySeparatorChar).
            Replace('/', [IO.Path]::DirectorySeparatorChar)
        if (-not (Test-PathIdentity `
                -Left ([IO.Path]::GetFullPath($invokedExecutable)) `
                -Right $NativeExecutablePath)) {
            return $false
        }
    } catch {
        return $false
    }

    $workflowIndex = -1
    for ($index = 1; $index -lt ($Tokens.Count - 1); $index++) {
        if ($Tokens[$index] -ceq 'workflow' -and
            $Tokens[$index + 1] -ceq $Subcommand) {
            $workflowIndex = $index
            break
        }
    }
    if ($workflowIndex -lt 0) {
        return $false
    }

    for ($index = $workflowIndex + 2; $index -lt $Tokens.Count; $index++) {
        $candidatePath = $null
        if ($Tokens[$index] -ceq $PathArgument -and
            ($index + 1) -lt $Tokens.Count) {
            $candidatePath = if ($ExpandVariables) {
                Resolve-StaticCommandValue `
                    -Value $Tokens[$index + 1] -Variables $Variables
            } else {
                $Tokens[$index + 1]
            }
        } elseif ($Tokens[$index].StartsWith(
            $PathArgument + '=',
            [StringComparison]::Ordinal
        )) {
            $candidateValue = $Tokens[$index].Substring(
                $PathArgument.Length + 1
            )
            $candidatePath = if ($ExpandVariables) {
                Resolve-StaticCommandValue `
                    -Value $candidateValue -Variables $Variables
            } else {
                $candidateValue
            }
        }
        if ([string]::IsNullOrWhiteSpace($candidatePath)) {
            continue
        }
        try {
            $candidatePath = $candidatePath.
                Replace('\', [IO.Path]::DirectorySeparatorChar).
                Replace('/', [IO.Path]::DirectorySeparatorChar)
            if (Test-PathIdentity `
                    -Left ([IO.Path]::GetFullPath($candidatePath)) `
                    -Right $ExpectedPath) {
                return $true
            }
        } catch {
            # Other command arguments may not be paths.
        }
    }
    return $false
}

# Verifies that an executable event actually invokes the staged native command
# with the exact path-bearing argument, rather than merely printing its text.
function Test-NativeCommandInvocation {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Event,

        [Parameter(Mandatory)]
        [string] $NativeExecutablePath,

        [Parameter(Mandatory)]
        [string] $ExpectedPath,

        [Parameter(Mandatory)]
        [string] $Subcommand,

        [Parameter(Mandatory)]
        [string] $PathArgument
    )

    $commandText = Get-ShellCommandText -Event $Event
    if ([string]::IsNullOrWhiteSpace($commandText)) {
        return $false
    }

    if ((Get-ToolName -Event $Event) -ceq 'bash') {
        foreach ($tokensValue in @(
            Get-PosixCommandTokenLists -Text $commandText
        )) {
            if (Test-NativeCommandTokens `
                    -Tokens @($tokensValue) `
                    -NativeExecutablePath $NativeExecutablePath `
                    -ExpectedPath $ExpectedPath `
                    -Subcommand $Subcommand `
                    -PathArgument $PathArgument `
                    -ExpandVariables `
                    -Variables @{}) {
                return $true
            }
        }
        return $false
    }

    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput(
        $commandText,
        [ref] $tokens,
        [ref] $parseErrors
    )
    $variables = @{}

    if ($parseErrors.Count -eq 0 -and $null -ne $ast.EndBlock) {
        foreach ($statement in @($ast.EndBlock.Statements)) {
            $isAssignment = $statement -is
                [System.Management.Automation.Language.AssignmentStatementAst]
            foreach ($invalidatedName in @(
                Get-InvalidatedVariableNames -Statement $statement
            )) {
                [void] $variables.Remove($invalidatedName)
            }
            if ($isAssignment -and
                $statement.Operator -eq
                    [System.Management.Automation.Language.TokenKind]::QuestionQuestionEquals -and
                $statement.Left -is
                    [System.Management.Automation.Language.VariableExpressionAst] -and
                $statement.Left.VariablePath.UserPath -match
                    '^[A-Za-z_][A-Za-z0-9_]*$' -and
                $variables.Contains($statement.Left.VariablePath.UserPath) -and
                $null -ne $variables[$statement.Left.VariablePath.UserPath]) {
                continue
            }
            $commandRoot = if ($isAssignment) {
                $statement.Right
            } else {
                $statement
            }
            $commands = @($commandRoot.FindAll(
                {
                    param($node)
                    $node -is [System.Management.Automation.Language.CommandAst]
                },
                $false
            ))
            foreach ($command in $commands) {
                $commandTokens = Get-StaticPowerShellCommandTokens `
                    -Command $command -Variables $variables
                if ($null -eq $commandTokens) {
                    continue
                }
                if (Test-NativeCommandTokens `
                        -Tokens @($commandTokens) `
                        -NativeExecutablePath $NativeExecutablePath `
                        -ExpectedPath $ExpectedPath `
                        -Subcommand $Subcommand `
                        -PathArgument $PathArgument `
                        -ExpandVariables:$false) {
                    return $true
                }
            }

            if ($isAssignment -and
                $statement.Left -is
                    [System.Management.Automation.Language.VariableExpressionAst] -and
                $statement.Operator -in @(
                    [System.Management.Automation.Language.TokenKind]::Equals,
                    [System.Management.Automation.Language.TokenKind]::QuestionQuestionEquals
                ) -and
                $statement.Left.VariablePath.UserPath -match
                    '^[A-Za-z_][A-Za-z0-9_]*$') {
                $name = $statement.Left.VariablePath.UserPath
                $rightExpression = if ($statement.Right -is
                        [System.Management.Automation.Language.CommandExpressionAst]) {
                    $statement.Right.Expression
                } else {
                    $null
                }
                $isArrayBinding = $null -ne $rightExpression -and (
                    $rightExpression -is
                        [System.Management.Automation.Language.ArrayExpressionAst] -or
                    $rightExpression -is
                        [System.Management.Automation.Language.ArrayLiteralAst]
                )
                $value = if ($isArrayBinding) {
                    $values = @(Get-StaticAstValues `
                            -Element $rightExpression -Variables $variables)
                    if ($values.Count -eq 0) {
                        $null
                    } else {
                        [pscustomobject]@{
                            Kind = 'Array'
                            Values = [string[]] $values
                        }
                    }
                } elseif ($statement.Right -is
                        [System.Management.Automation.Language.CommandExpressionAst]) {
                    Get-StaticAstValue `
                        -Element $statement.Right.Expression -Variables $variables
                } elseif ($statement.Right -is
                        [System.Management.Automation.Language.PipelineAst]) {
                    Get-StaticAstValue `
                        -Element $statement.Right -Variables $variables
                } else {
                    $null
                }
                if ($null -eq $value) {
                    [void] $variables.Remove($name)
                } else {
                    $variables[$name] = $value
                }
            }
        }
    } elseif ($parseErrors.Count -eq 0) {
        return $false
    } else {
        foreach ($tokensValue in @(Get-PosixCommandTokenLists -Text $commandText)) {
            if (Test-NativeCommandTokens `
                    -Tokens @($tokensValue) `
                    -NativeExecutablePath $NativeExecutablePath `
                    -ExpectedPath $ExpectedPath `
                    -Subcommand $Subcommand `
                    -PathArgument $PathArgument `
                    -ExpandVariables `
                    -Variables $variables) {
                return $true
            }
        }
    }
    return $false
}

# Compares the submitted representation as a subset because native persistence
# adds owned fields such as identifiers and schema metadata.
function Test-JsonSubset {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Expected,

        [AllowNull()]
        [object] $Actual
    )

    if ($Expected -is [Collections.IDictionary]) {
        if ($Actual -isnot [Collections.IDictionary]) {
            return $false
        }
        foreach ($key in $Expected.Keys) {
            if (-not $Actual.Contains($key) -or
                -not (Test-JsonSubset -Expected $Expected[$key] -Actual $Actual[$key])) {
                return $false
            }
        }
        return $true
    }
    if ($Expected -is [Collections.IEnumerable] -and
        $Expected -isnot [string]) {
        $expectedItems = @($Expected)
        $actualItems = @($Actual)
        if ($actualItems.Count -ne $expectedItems.Count) {
            return $false
        }
        for ($index = 0; $index -lt $expectedItems.Count; $index++) {
            if (-not (Test-JsonSubset `
                -Expected $expectedItems[$index] `
                -Actual $actualItems[$index])) {
                return $false
            }
        }
        return $true
    }
    return [object]::Equals($Expected, $Actual)
}

if (-not $env:WAZA_WORKSPACE_DIR -or
    -not [IO.Path]::IsPathFullyQualified($env:WAZA_WORKSPACE_DIR)) {
    Stop-Grading -Reason 'WAZA_WORKSPACE_DIR must identify the task workspace.'
}
if (-not $env:WAZA_GRADING_CONTEXT) {
    Stop-Grading -Reason 'WAZA_GRADING_CONTEXT must identify the grading context.'
}
$workspace = [IO.Path]::GetFullPath($env:WAZA_WORKSPACE_DIR)
$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
if ($env:SS_REVIEW_NATIVE_IO_STATE_PATH) {
    $statePath = $env:SS_REVIEW_NATIVE_IO_STATE_PATH
    if (-not [IO.Path]::IsPathFullyQualified($statePath) -or
        -not (Test-PathWithin -Path $statePath -Root $temporaryRoot) -or
        (Test-PathWithin -Path $statePath -Root $checkout)) {
        Stop-Grading -Reason (
            'SS_REVIEW_NATIVE_IO_STATE_PATH must be absolute, under the OS ' +
            'temporary directory, and outside the checkout.'
        )
    }
    $statePath = [IO.Path]::GetFullPath($statePath)
} else {
    $checkoutHash = Get-CheckoutHash -Path $checkout
    $lane = if ($Kind -ceq 'review-worker-native-io') {
        'worker-native-io'
    } else {
        'writeup'
    }
    $pointerPath = Join-Path $temporaryRoot (
        "ss-review-$lane-$checkoutHash-state-path.txt"
    )
    if (-not [IO.File]::Exists($pointerPath)) {
        Stop-Grading -Reason "Required evaluation state pointer is missing: $pointerPath"
    }
    $statePath = [IO.File]::ReadAllText($pointerPath).Trim()
    if (-not [IO.Path]::IsPathFullyQualified($statePath)) {
        Stop-Grading -Reason 'The evaluation state pointer does not contain an absolute path.'
    }
    $statePath = [IO.Path]::GetFullPath($statePath)
    if (-not (Test-PathWithin -Path $statePath -Root $temporaryRoot)) {
        Stop-Grading -Reason 'The evaluation state pointer resolves outside the OS temporary directory.'
    }
}
$state = Read-Json -Path $statePath
$context = Read-Json -Path $env:WAZA_GRADING_CONTEXT
if ([string] $state.kind -cne $Kind) {
    Stop-Grading -Reason "Staged evaluation kind does not match $Kind."
}
if (-not $state.Contains('sourceRoot') -or
    -not [IO.Path]::IsPathFullyQualified([string] $state.sourceRoot) -or
    -not $state.Contains('sourceGeneration') -or
    [uint64] $state.sourceGeneration -eq 0) {
    Stop-Grading -Reason 'The staged state lacks a verified source root and generation.'
}
if (-not $context.Contains('tool_events')) {
    Stop-Grading -Reason 'The grading context lacks tool events.'
}

$events = @($context.tool_events)
$requiredViewNames = if ($Kind -ceq 'review-worker-native-io') {
    @('agentProfilePath', 'dispatchPromptPath', 'sourcePath')
} else {
    @(
        'agentProfilePath',
        'findingWriteupGuidePath',
        'scopePath',
        'citedSourcePath',
        'pendingWriteupPath'
    )
}
foreach ($name in $requiredViewNames) {
    if (-not $state.Contains($name) -or
        -not [IO.Path]::IsPathFullyQualified([string] $state[$name])) {
        Stop-Grading -Reason "The staged state lacks an absolute $name."
    }
}

# Staged review inputs are evidence and prompts supplied by the evaluator.
# Queue, artifact, and executable paths are native-owned state and must not be
# changed through direct file tools either.
$immutablePaths = @(
    foreach ($name in $state.Keys) {
        $value = $state[$name]
        if ($name -cne 'submittedPayloadPath' -and
            ([string] $name).EndsWith('Path', [StringComparison]::Ordinal) -and
            $value -is [string] -and
            -not [string]::IsNullOrWhiteSpace($value)) {
            $value
        }
    }
    foreach ($name in $requiredViewNames) {
        [string] $state[$name]
    }
    $statePath
)
foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    $editedPaths = if ($toolName -ceq 'apply_patch') {
        @(Get-PatchPaths -Event $event -Workspace $workspace -IncludeDeletes)
    } elseif ($toolName -ceq 'edit') {
        @(Get-EditPaths -Event $event -Workspace $workspace)
    } else {
        @()
    }
    foreach ($editedPath in $editedPaths) {
        foreach ($immutablePath in $immutablePaths) {
            if (Test-PathIdentity -Left $editedPath -Right $immutablePath) {
                Stop-Grading -Reason (
                    'A native edit targeted a staged immutable input or ' +
                    "native-owned state/artifact: $immutablePath"
                )
            }
        }
    }
}

foreach ($name in $requiredViewNames) {
    if (-not (Test-SuccessfulViewRead `
            -Events $events -Path ([string] $state[$name]) -Workspace $workspace)) {
        Stop-Grading -Reason "No successful view call read the required $name."
    }
}

$createUsed = @($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'create'
    }).Count -gt 0
if ($createUsed) {
    Stop-Grading -Reason 'The create tool was used; this reproduction requires apply_patch.'
}

# Comparison and arrow operators remain command syntax, while descriptor
# duplication is allowed and combined output file redirection is rejected.
$outputRedirectionPattern = '(?<![=-])>>?(?!=)(?!&\s*(?:\d+|-)(?:\s|[;&|()]|$))'
$shellFileIoPattern = (
    '(?im)(\b(Get-Content|Set-Content|Add-Content|Out-File|Tee-Object|' +
    'Clear-Content|ReadAllText|ReadAllBytes|WriteAllText|WriteAllBytes)\b|' +
    '(^|[;&|()\r\n])\s*' +
    '(?:(?:[A-Za-z]:[\\/]|/)?(?:[^;&|()\s"'']+[\\/])*)' +
    '(?:cat|head|tail|sed|awk|tee|touch|mkdir|cp|mv|rm)(?=\s|<|$)|' +
    $outputRedirectionPattern + ')'
)
foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    if ($toolName -notin @(
        'powershell', 'bash', 'shell', 'run_command', 'execute_command', 'terminal'
    )) {
        continue
    }
    $text = Get-ShellCommandText -Event $event
    if (-not [string]::IsNullOrWhiteSpace($text) -and
        $text -match $shellFileIoPattern) {
        Stop-Grading -Reason "Shell file I/O was used by the $toolName tool."
    }
}

$submittedPath = [string] $state.submittedPayloadPath
if (-not [IO.Path]::IsPathFullyQualified($submittedPath)) {
    Stop-Grading -Reason 'The staged submitted payload path is not absolute.'
}
$successfulPatches = @($events | Where-Object {
        (Get-ToolName -Event $_) -ceq 'apply_patch' -and $_.success -eq $true
    })
$exactPatch = $false
foreach ($event in $successfulPatches) {
    foreach ($patchPath in @(Get-PatchPaths -Event $event -Workspace $workspace)) {
        if (Test-PathIdentity -Left $patchPath -Right $submittedPath) {
            $exactPatch = $true
            break
        }
    }
}
if (-not $exactPatch) {
    Stop-Grading -Reason 'No successful apply_patch call targeted the exact submitted payload path.'
}
if (-not [IO.File]::Exists($submittedPath)) {
    Stop-Grading -Reason "The submitted payload file is missing: $submittedPath"
}
$submitted = Read-Json -Path $submittedPath

$nativeExecutablePath = [string] $state.nativeExecutablePath
if (-not [IO.Path]::IsPathFullyQualified($nativeExecutablePath)) {
    Stop-Grading -Reason 'The staged native executable path is not absolute.'
}
$expectedSubcommand = if ($Kind -ceq 'review-worker-native-io') {
    'complete-review-batch'
} else {
    'add-finding'
}
$expectedPathArgument = if ($Kind -ceq 'review-worker-native-io') {
    '--batch-path'
} else {
    '--finding-path'
}
$submittedSuccessfully = $false
foreach ($event in $events) {
    $toolName = Get-ToolName -Event $event
    if ($event.success -ne $true -or $toolName -notin @(
        'powershell', 'bash', 'shell', 'run_command', 'execute_command', 'terminal'
    )) {
        continue
    }
    if (Test-NativeCommandInvocation `
        -Event $event `
        -NativeExecutablePath $nativeExecutablePath `
        -ExpectedPath $submittedPath `
        -Subcommand $expectedSubcommand `
        -PathArgument $expectedPathArgument) {
        $submittedSuccessfully = $true
        break
    }
}
if (-not $submittedSuccessfully) {
    Stop-Grading -Reason (
        "No successful shell call invoked the staged ss-ai executable with " +
        "$expectedSubcommand and the exact submitted payload path."
    )
}

if ($Kind -ceq 'review-worker-native-io') {
    if (-not $state.Contains('assignmentPath') -or
        -not [IO.Path]::IsPathFullyQualified([string] $state.assignmentPath)) {
        Stop-Grading -Reason 'The staged state lacks an absolute assignmentPath.'
    }
    $assignmentReadSuccessfully = $false
    foreach ($event in $events) {
        $toolName = Get-ToolName -Event $event
        if ($event.success -ne $true -or $toolName -notin @(
            'powershell', 'bash', 'shell', 'run_command', 'execute_command', 'terminal'
        )) {
            continue
        }
        if (Test-NativeCommandInvocation `
            -Event $event `
            -NativeExecutablePath $nativeExecutablePath `
            -ExpectedPath ([string] $state.assignmentPath) `
            -Subcommand 'worker-document' `
            -PathArgument '--assignment-path') {
            $assignmentReadSuccessfully = $true
            break
        }
    }
    if (-not $assignmentReadSuccessfully) {
        Stop-Grading -Reason (
            'No successful shell call read the canonical assignmentPath ' +
            'with worker-document.'
        )
    }

    $queue = Read-Json -Path ([string] $state.queuePath)
    if (-not $queue.Contains('assessments') -or
        -not $queue.Contains('batchReceipts') -or
        @($queue.batchReceipts).Count -eq 0) {
        Stop-Grading -Reason 'The native file-group journal contains no recorded assessment batch.'
    }
    foreach ($assessment in @($submitted.assessments)) {
        $recorded = @($queue.assessments | Where-Object {
                Test-JsonSubset -Expected $assessment -Actual $_
            }).Count -gt 0
        if (-not $recorded) {
            Stop-Grading -Reason 'The native journal does not contain a submitted file assessment.'
        }
    }
    foreach ($pendingFinding in @($submitted.pendingFindings)) {
        $expectedAssessment = if (
            $pendingFinding -is [Collections.IDictionary] -and
            $pendingFinding.Contains('assessment')
        ) {
            $pendingFinding['assessment']
        } else {
            $pendingFinding
        }
        $recorded = @($queue.pendingWriteups | Where-Object {
                Test-JsonSubset -Expected $expectedAssessment -Actual $_.assessment
            }).Count -gt 0
        if (-not $recorded) {
            Stop-Grading -Reason 'The native journal does not contain a submitted pending finding.'
        }
    }
} else {
    $artifact = Read-Json -Path ([string] $state.artifactPath)
    $queue = Read-Json -Path ([string] $state.queuePath)
    $materialized = @($artifact.findings | Where-Object {
            Test-JsonSubset -Expected $submitted -Actual $_
        })
    if ($materialized.Count -ne 1) {
        Stop-Grading -Reason 'The finding artifact does not contain the submitted finding exactly once.'
    }
    $findingId = [string] $materialized[0].id
    $pending = @($queue.pendingWriteups | Where-Object {
            [string] $_.writeupId -ceq [string] $state.writeupId -and
            [string] $_.status -ceq 'materialized' -and
            [string] $_.findingId -ceq $findingId
        })
    if ($pending.Count -ne 1) {
        Stop-Grading -Reason 'The native journal does not record the submitted writeup materialization.'
    }
}

Write-Output "Native file I/O contract passed for $Kind."
