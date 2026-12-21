#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeDiscovery {
    $schemaCases = @(
        @{
            Name = 'workflow data'
            Path = 'skills\ss-review\schemas\workflow-data.schema.json'
            Selector = '#/$defs/workerAssignment'
        }
        @{
            Name = 'learning workflow'
            Path = 'skills\ss-review\schemas\learning-workflow.schema.json'
            Selector = $null
        }
        @{
            Name = 'comment authorship'
            Path = 'skills\ss-review\schemas\comment-authorship.schema.json'
            Selector = $null
        }
        @{
            Name = 'focus-area verdicts'
            Path = 'skills\ss-autoreapprove\schemas\focus-area-verdicts.schema.json'
            Selector = $null
        }
        @{
            Name = 'candidate review'
            Path = 'skills\ss-test-audit\schemas\candidate-review.schema.json'
            Selector = $null
        }
        @{
            Name = 'clarification group overlay'
            Path = 'skills\ss-test-audit\schemas\clarification-group-overlay.schema.json'
            Selector = $null
        }
        @{
            Name = 'classification batch'
            Path = 'skills\ss-test-audit\schemas\classification-batch.schema.json'
            Selector = $null
        }
        @{
            Name = 'compact submission'
            Path = 'skills\ss-test-audit\schemas\compact-submission.schema.json'
            Selector = $null
        }
        @{
            Name = 'comparison'
            Path = 'skills\ss-test-audit\schemas\comparison.schema.json'
            Selector = $null
        }
        @{
            Name = 'contract profile'
            Path = 'skills\ss-test-audit\schemas\contract-profile.schema.json'
            Selector = $null
        }
        @{
            Name = 'details'
            Path = 'skills\ss-test-audit\schemas\details.schema.json'
            Selector = $null
        }
        @{
            Name = 'inventory corrections'
            Path = 'skills\ss-test-audit\schemas\inventory-corrections.schema.json'
            Selector = $null
        }
        @{
            Name = 'summary'
            Path = 'skills\ss-test-audit\schemas\summary.schema.json'
            Selector = $null
        }
    )
}

BeforeAll {
    $script:RepoRoot = Split-Path -Parent $PSScriptRoot

    function Test-SchemaInstance {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            $Schema,

            [Parameter(Mandatory)]
            [AllowNull()]
            $Value
        )

        Test-Json -Json (
            ConvertTo-Json -InputObject $Value -Depth 100 -Compress
        ) -Schema (
            ConvertTo-Json -InputObject $Schema -Depth 100 -Compress
        ) -ErrorAction SilentlyContinue
    }

    function Resolve-LocalSchemaReference {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            $Root,

            [Parameter(Mandatory)]
            [string] $Reference
        )

        $value = $Root
        foreach ($segment in ($Reference -replace '^#/', '' -split '/')) {
            $value = $value[$segment.Replace('~1', '/').Replace('~0', '~')]
        }
        $value
    }

    function Merge-ObjectExample {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            $Target,

            [Parameter(Mandatory)]
            $Source
        )

        if ($Source -isnot [Collections.IDictionary]) { return }
        foreach ($key in $Source.Keys) {
            if (-not $Target.Contains($key)) {
                $Target[$key] = $Source[$key]
            }
        }
    }

    function Copy-ObjectExample {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            $Source
        )

        $copy = @{}
        Merge-ObjectExample -Target $copy -Source $Source
        $copy
    }

    function New-SchemaExample {
        [CmdletBinding(PositionalBinding = $false)]
        param(
            [Parameter(Mandatory)]
            $Schema,

            [Parameter(Mandatory)]
            $Root,

            [switch] $IncludeOptional
        )

        if ($Schema.ContainsKey('$ref')) {
            return New-SchemaExample -Schema (
                Resolve-LocalSchemaReference -Root $Root -Reference $Schema['$ref']
            ) -Root $Root
        }
        if ($Schema.ContainsKey('const')) { return $Schema['const'] }
        if ($Schema.ContainsKey('enum')) { return $Schema['enum'][0] }
        if ($Schema.ContainsKey('oneOf')) {
            foreach ($candidate in $Schema['oneOf']) {
                if ($candidate['type'] -eq 'null') { return $null }
                $value = New-SchemaExample -Schema $candidate -Root $Root
                if (Test-SchemaInstance -Schema $Schema -Value $value) { return $value }
            }
            throw 'No oneOf branch produced a compatible schema example.'
        }
        if ($Schema.ContainsKey('anyOf')) {
            foreach ($candidate in $Schema['anyOf']) {
                if ($candidate['type'] -eq 'null') { return $null }
                $value = New-SchemaExample -Schema $candidate -Root $Root
                if (Test-SchemaInstance -Schema $Schema -Value $value) { return $value }
            }
            throw 'No anyOf branch produced a compatible schema example.'
        }

        $type = $Schema['type']
        if ($type -is [Array]) {
            $type = $type | Where-Object { $_ -ne 'null' } | Select-Object -First 1
        }
        switch ($type) {
            'object' {
                $example = [ordered]@{}
                $required = if ($IncludeOptional -and $Schema.ContainsKey('properties')) {
                    @($Schema['properties'].Keys)
                } elseif ($Schema.ContainsKey('required')) {
                    @($Schema['required'])
                } else {
                    @()
                }
                foreach ($name in $required) {
                    $property = $Schema['properties'][$name]
                    $example[$name] = New-SchemaExample -Schema $property -Root $Root
                }
                if (-not $Schema.ContainsKey('allOf')) { return $example }
                foreach ($rule in @($Schema['allOf'])) {
                    $applies = $true
                    if ($rule.ContainsKey('if')) {
                        $applies = Test-SchemaInstance -Schema $rule['if'] -Value $example
                    }
                    $branch = if ($applies -and $rule.ContainsKey('then')) {
                        $rule['then']
                    } elseif (-not $applies -and $rule.ContainsKey('else')) {
                        $rule['else']
                    } else {
                        $rule
                    }
                    if (-not $branch.ContainsKey('properties') -and
                        -not $branch.ContainsKey('required') -and
                        -not $branch.ContainsKey('allOf') -and
                        -not $branch.ContainsKey('type')) {
                        continue
                    }
                    $derived = New-SchemaExample -Schema $branch -Root $Root -IncludeOptional
                    if ($derived -is [Collections.IDictionary]) {
                        foreach ($key in $derived.Keys) {
                            $example[$key] = $derived[$key]
                        }
                    }
                }
                return $example
            }
            'array' {
                $minimum = if ($Schema.ContainsKey('minItems')) { [int]$Schema['minItems'] } else { 0 }
                $items = @(
                    for ($index = 0; $index -lt $minimum; $index++) {
                        New-SchemaExample -Schema $Schema['items'] -Root $Root
                    }
                )
                return ,$items
            }
            'string' {
                $candidates = @(
                    'value'
                    ('A' * 64 -join '')
                    ('a' * 64 -join '')
                    'T000001'
                    'shard-001'
                    '2000-01-01T00:00:00Z'
                )
                foreach ($candidate in $candidates) {
                    if (Test-SchemaInstance -Schema $Schema -Value $candidate) {
                        return $candidate
                    }
                }
                throw "No representative string satisfies the generated schema: $(
                    ConvertTo-Json -InputObject $Schema -Depth 20 -Compress
                )"
            }
            'integer' {
                if ($Schema.ContainsKey('minimum')) { return [long]$Schema['minimum'] }
                if ($Schema.ContainsKey('exclusiveMinimum')) {
                    return ([long]$Schema['exclusiveMinimum'] + 1)
                }
                return 0
            }
            'number' {
                if ($Schema.ContainsKey('minimum')) { return [double]$Schema['minimum'] }
                return 0.0
            }
            'boolean' { return $true }
            'null' { return $null }
            default {
                if ($Schema.ContainsKey('properties')) {
                    return New-SchemaExample -Schema (
                        $Schema + @{ type = 'object' }
                    ) -Root $Root -IncludeOptional:$IncludeOptional
                }
                throw "Cannot synthesize a payload for schema type '$type'."
            }
        }
    }

}

Describe 'Generated schema PowerShell interop' {
    It 'loads and enforces valid and invalid payloads for <Name>' -ForEach $schemaCases {
        $schemaPath = Join-Path $script:RepoRoot $Path
        $schema = Get-Content -LiteralPath $schemaPath -Raw | ConvertFrom-Json -AsHashtable
        $effective = $schema
        if ($Selector) {
            $effective = Copy-ObjectExample -Source $schema
            $effective['$ref'] = $Selector
        }

        $valid = New-SchemaExample -Schema $effective -Root $effective
        Test-Json -Json (ConvertTo-Json -InputObject $valid -Depth 100 -Compress) `
            -SchemaFile $schemaPath | Should -BeTrue

        $invalid = if ($valid -is [Collections.IDictionary]) {
            Copy-ObjectExample -Source $valid
        } else {
            [ordered]@{ value = $valid }
        }
        $invalid['unexpectedProperty'] = $true
        Test-Json -Json (ConvertTo-Json -InputObject $invalid -Depth 100 -Compress) `
            -SchemaFile $schemaPath -ErrorAction SilentlyContinue | Should -BeFalse
    }
}
