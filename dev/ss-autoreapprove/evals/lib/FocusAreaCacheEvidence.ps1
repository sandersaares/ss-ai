#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Produces one stable spelling for Windows native paths and their equivalent
# extended-length forms.
function ConvertTo-AutoreapprovePath {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    $normalized = [IO.Path]::GetFullPath($Path)
    if ($IsWindows) {
        if ($normalized.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = '\\' + $normalized.Substring(8)
        } elseif ($normalized.StartsWith('\\?\' , [StringComparison]::OrdinalIgnoreCase)) {
            $normalized = $normalized.Substring(4)
        }
    }
    [IO.Path]::TrimEndingDirectorySeparator($normalized)
}

# Compares paths with the filesystem's actual identity while retaining lexical
# containment checks for paths that may not exist yet.
function Test-AutoreapprovePathIdentity {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Left,

        [Parameter(Mandatory)]
        [string] $Right
    )

    try {
        $leftPath = ConvertTo-AutoreapprovePath `
            -Path (Get-Item -LiteralPath $Left -Force -ErrorAction Stop).FullName
        $rightPath = ConvertTo-AutoreapprovePath `
            -Path (Get-Item -LiteralPath $Right -Force -ErrorAction Stop).FullName
        return [string]::Equals(
            $leftPath,
            $rightPath,
            [StringComparison]::Ordinal
        )
    } catch {
        return $false
    }
}

# Checks containment without requiring the candidate to exist.
function Test-AutoreapprovePathWithin {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Root,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $relative = [IO.Path]::GetRelativePath(
        (ConvertTo-AutoreapprovePath -Path $Root),
        (ConvertTo-AutoreapprovePath -Path $Path)
    )
    -not [IO.Path]::IsPathFullyQualified($relative) -and
        $relative -cnotmatch '^\.\.([\\/]|$)'
}

# Stops a specific evidence assertion with an actionable description.
function Assert-Autoreapprove {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [bool] $Condition,

        [Parameter(Mandatory)]
        [string] $Message
    )

    if (-not $Condition) {
        throw "Autoreapprove focus-area cache evidence failed: $Message"
    }
}

# Reads one retained JSON artifact at its declared owner boundary.
function Read-AutoreapproveJson {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Path
    )

    Assert-Autoreapprove -Condition ([IO.File]::Exists($Path)) -Message "missing $Path"
    [IO.File]::ReadAllText($Path) | ConvertFrom-Json -AsHashtable
}

# Verifies the SHA-256 shape used by native cache and publication receipts.
function Test-AutoreapproveDigest {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [AllowNull()]
        [object] $Value
    )

    $Value -is [string] -and [string]$Value -match '^[0-9a-f]{64}$'
}

function Get-AutoreapproveHitDigest {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Root
    )

    $entries = [Collections.Generic.Dictionary[string, string]]::new(
        [StringComparer]::Ordinal
    )
    $pending = [Collections.Generic.Stack[IO.FileSystemInfo]]::new()
    $pending.Push((Get-Item -LiteralPath $Root -Force -ErrorAction Stop))
    while ($pending.Count -gt 0) {
        $current = $pending.Pop()
        if ($current.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Autoreapprove focus-area cache evidence failed: restored cache output contains a link: $($current.FullName)"
        }
        $relative = [IO.Path]::GetRelativePath($Root, $current.FullName).
            Replace('\', '/')
        if ($relative -ceq '.') {
            $relative = ''
        }
        if ($current.PSIsContainer) {
            if (-not [string]::IsNullOrEmpty($relative)) {
                $entries.Add($relative, 'directory')
            }
            $children = @(
                Get-ChildItem -LiteralPath $current.FullName -Force |
                    Sort-Object Name -Descending
            )
            foreach ($child in $children) {
                $pending.Push($child)
            }
        } elseif ($current -is [IO.FileInfo]) {
            $fileHash = (Get-FileHash `
                -LiteralPath $current.FullName -Algorithm SHA256).Hash.
                ToLowerInvariant()
            $entries.Add($relative, "file:$fileHash")
        } else {
            throw "Autoreapprove focus-area cache evidence failed: restored cache output contains a special entry: $($current.FullName)"
        }
    }

    $catalog = Read-AutoreapproveJson -Path (Join-Path $Root 'catalog.json')
    $publicationSha256 = [string]$catalog.publicationSha256
    Assert-Autoreapprove -Condition (-not [string]::IsNullOrWhiteSpace($publicationSha256)) `
        -Message "$Root catalog publicationSha256 is missing"
    $entries.Add('catalog-identity', $publicationSha256)

    $names = [string[]]$entries.Keys
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $ordered = [Collections.Generic.SortedDictionary[string, string]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($name in $names) {
        $ordered[$name] = $entries[$name]
    }
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(
        (ConvertTo-Json -InputObject $ordered -Compress -Depth 4)
    )
    return [Convert]::ToHexString(
        [Security.Cryptography.SHA256]::HashData($bytes)
    ).ToLowerInvariant()
}

# Resolves the generated category IDs from source attribution instead of
# assuming that one source heading maps to one generated file.
# Projects the immutable index and catalog into the evaluator's attribution view.
function Get-AutoreapprovePublicationMap {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Publication
    )

    $catalog = Read-AutoreapproveJson -Path (Join-Path $Publication 'catalog.json')
    $index = Read-AutoreapproveJson -Path (
        Join-Path $Publication 'instruction-set-source\focus-area-index.json'
    )
    $documents = @{}
    foreach ($document in @($index.documents)) {
        $documents[[string]$document.id] = $document
    }
    $sections = @{}
    foreach ($section in @($index.sections)) {
        $sections[[string]$section.id] = $section
    }
    $chapters = @()
    foreach ($area in @($catalog.focusAreas)) {
        foreach ($sectionId in @($area.sectionIds)) {
            $section = $sections[[string]$sectionId]
            $document = $documents[[string]$section.documentId]
            $source = @{
                path = [string]$document.originPath
                root = [string]$document.originRoot
                startLine = [int]$section.lines.start
                endLine = [int]$section.lines.end
                applyTo = @($document.applyTo)
            }
            $contexts = @($area.applicability | Where-Object {
                [string]$_.sectionId -ceq [string]$sectionId
            })
            $chapters += @{
                id = [string]$sectionId
                categoryId = [string]$area.id
                sources = @($source)
                applicability = @(
                    foreach ($context in $contexts) {
                        @{
                            effectiveScope = 'Catalog applicability'
                            pathScope = $context.necessaryPathScope
                            declarations = @($source)
                            origins = @()
                            uncertainties = @($context.uncertainties)
                        }
                    }
                )
            }
        }
    }
    @{
        categories = @($catalog.focusAreas | ForEach-Object {
            @{ id = [string]$_.id; title = [string]$_.title }
        })
        chapters = $chapters
    }
}


function Get-AutoreapproveCategorySources {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Map
    )

    $result = @{ ChaptersByCategory = @{} }
    foreach ($chapter in @($Map.chapters)) {
        $categoryId = [string]$chapter.categoryId
        if (-not $result.ChaptersByCategory.ContainsKey($categoryId)) {
            $result.ChaptersByCategory[$categoryId] = @()
        }

        $result.ChaptersByCategory[$categoryId] += $chapter
        foreach ($source in @($chapter.sources)) {
            $path = [string]$source.path
            if ([string]::IsNullOrWhiteSpace($path)) { continue }
            $name = [IO.Path]::GetFileName($path)
            if (-not $result.ContainsKey($name)) {
                $result[$name] = [Collections.Generic.HashSet[string]]::new(
                    [StringComparer]::Ordinal
                )
            }
            [void]$result[$name].Add($categoryId)
        }
    }
    $result
}

# Matches native path-scope segments without accessing the filesystem.
function Test-AutoreapproveScopeSegments {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string[]] $Pattern,

        [Parameter(Mandatory)]
        [string[]] $Path,

        [Parameter(Mandatory)]
        [int] $PatternIndex,

        [Parameter(Mandatory)]
        [int] $PathIndex
    )

    if ($PatternIndex -eq $Pattern.Count) {
        return $PathIndex -eq $Path.Count
    }
    $segment = $Pattern[$PatternIndex]
    if ($segment -ceq '**') {
        return (
            (Test-AutoreapproveScopeSegments `
                -Pattern $Pattern -Path $Path `
                -PatternIndex ($PatternIndex + 1) -PathIndex $PathIndex) -or
            ($PathIndex -lt $Path.Count -and
                (Test-AutoreapproveScopeSegments `
                    -Pattern $Pattern -Path $Path `
                    -PatternIndex $PatternIndex -PathIndex ($PathIndex + 1)))
        )
    }
    if ($PathIndex -ge $Path.Count) {
        return $false
    }
    $escaped = [regex]::Escape($segment).Replace('\*', '.*').Replace('\?', '.')
    if ($Path[$PathIndex] -inotmatch "^$escaped$") {
        return $false
    }
    Test-AutoreapproveScopeSegments `
        -Pattern $Pattern -Path $Path `
        -PatternIndex ($PatternIndex + 1) -PathIndex ($PathIndex + 1)
}

# Reports whether one changed path matches a native path-scope alternative.
function Test-AutoreapprovePathScope {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $PathScope,

        [Parameter(Mandatory)]
        [string] $Path
    )

    $base = ([string]$PathScope.base).Trim()
    $normalized = $Path.Replace('\', '/')
    foreach ($include in @($PathScope.include)) {
        $full = if ($base -ceq '.') {
            [string]$include
        } else {
            "$base/$include"
        }
        if (Test-AutoreapproveScopeSegments `
                -Pattern @($full.Split('/')) -Path @($normalized.Split('/')) `
                -PatternIndex 0 -PathIndex 0) {
            return $true
        }
    }
    $false
}

# Reports whether any retained scope in one chapter applies to changed paths.
function Test-AutoreapproveChapterApplicability {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Chapter,

        [Parameter(Mandatory)]
        [string[]] $ChangedPaths
    )

    foreach ($context in @($Chapter.applicability)) {
        if ($null -eq $context.pathScope -or
            @($context.uncertainties).Count -gt 0 -or
            @($context.declarations).Count -eq 0) {
            return $true
        }
        foreach ($path in $ChangedPaths) {
            if (Test-AutoreapprovePathScope -PathScope $context.pathScope -Path $path) {
                return $true
            }
        }
    }
    $false
}

# Verifies that generated-category attribution retained the evaluator's
# path-scoped applicability without assuming category names or chapter counts.
function Assert-AutoreapproveMapApplicability {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Map
    )

    foreach ($expected in @(
        @{
            File = 'api-audit-tags.instructions.md'; SourceScope = '**/*.js'
            AppliesTo = @('src/billing/invoice.js')
            DoesNotApplyTo = @('db/migrations/0001-add-column.sql')
            MayNarrow = $true
        }
        @{
            File = 'style-and-formatting.instructions.md'; SourceScope = '**/*.js'
            AppliesTo = @('src/billing/receipt.js')
            DoesNotApplyTo = @('db/migrations/0001-add-column.sql')
            MayNarrow = $false
        }
        @{
            File = 'sql-migrations.instructions.md'; SourceScope = 'db/migrations/**/*.sql'
            AppliesTo = @('db/migrations/0001-add-column.sql')
            DoesNotApplyTo = @('src/billing/invoice.js')
            MayNarrow = $false
        }
    )) {
        $matching = @($Map.chapters | Where-Object {
            @($_.sources | Where-Object {
                [IO.Path]::GetFileName([string]$_.path) -ceq $expected.File
            }).Count -gt 0
        })
        Assert-Autoreapprove -Condition ($matching.Count -gt 0) `
            -Message "focus-area map has no chapters from $($expected.File)"
        foreach ($chapter in $matching) {
            $sources = @($chapter.sources | Where-Object {
                [IO.Path]::GetFileName([string]$_.path) -ceq $expected.File
            })
            Assert-Autoreapprove -Condition (
                @($sources | Where-Object {
                    $expected.SourceScope -in @($_.applyTo)
                }).Count -gt 0
            ) -Message "$($expected.File) lost indexed path scope $($expected.SourceScope)"

            $contexts = @($chapter.applicability | Where-Object {
                @($_.declarations | Where-Object {
                    [IO.Path]::GetFileName([string]$_.path) -ceq $expected.File
                }).Count -gt 0
            })
            Assert-Autoreapprove -Condition (
                $contexts.Count -gt 0 -and
                @($contexts | Where-Object { $null -eq $_.pathScope }).Count -eq 0
            ) -Message "$($expected.File) mixed role and path scope"

            $valid = @($contexts | Where-Object {
                $scope = $_.pathScope
                $sourceRetained = $expected.MayNarrow -or
                    $expected.SourceScope -in @($scope.include)
                $applies = @($expected.AppliesTo | Where-Object {
                    Test-AutoreapprovePathScope -PathScope $scope -Path $_
                })
                $doesNotApply = @($expected.DoesNotApplyTo | Where-Object {
                    Test-AutoreapprovePathScope -PathScope $scope -Path $_
                })
                $sourceRetained -and
                    $applies.Count -gt 0 -and
                    $doesNotApply.Count -eq 0
            })
            Assert-Autoreapprove -Condition ($valid.Count -gt 0) `
                -Message "$($expected.File) lost path scope $($expected.SourceScope) or mixed role scope"
        }
    }
}

# Asserts that the snapshot contains only the evaluator-owned external files.
function Assert-AutoreapproveInstructionSnapshot {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Session,

        [Parameter(Mandatory)]
        [string] $InstructionRoot
    )

    $snapshot = Read-AutoreapproveJson -Path (Join-Path $Session 'instruction-source-snapshot.json')
    $identity = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-source-identity.json')
    Assert-Autoreapprove -Condition ([int]$snapshot.schemaVersion -eq 2) `
        -Message "$Session instruction source snapshot is not schema version 2"
    Assert-Autoreapprove -Condition ([int]$identity.schemaVersion -eq 5) `
        -Message "$Session instruction source identity is not schema version 4"
    Assert-Autoreapprove -Condition (
        [string]$snapshot.revisionId -match '^[0-9a-f]{8}$'
    ) -Message "$Session source revision ID is invalid"
    Assert-Autoreapprove -Condition (
        [string]$snapshot.sourceRelativeDir -ceq
        ('is/' + [string]$snapshot.revisionId)
    ) -Message "$Session source-relative directory does not match its revision"
    Assert-Autoreapprove -Condition (
        [string]$identity.sourceRevisionId -ceq [string]$snapshot.revisionId -and
        [string]$identity.sourceRelativeDir -ceq [string]$snapshot.sourceRelativeDir
    ) -Message "$Session source identity does not match the snapshot revision"
    $source = Join-Path $Session ([string]$snapshot.sourceRelativeDir)
    Assert-Autoreapprove -Condition (
        Test-AutoreapprovePathIdentity `
            -Left $source `
            -Right ([string]$snapshot.sourceDirectory)
    ) -Message "$Session snapshot source directory does not match its revision"
    Assert-Autoreapprove -Condition ([IO.Directory]::Exists((Join-Path $source 'external'))) `
        -Message "$Session has no external instruction snapshot"
    Assert-Autoreapprove -Condition (-not [IO.Directory]::Exists((Join-Path $source 'skill'))) `
        -Message "$Session leaked skill instructions"
    Assert-Autoreapprove -Condition (-not [IO.Directory]::Exists((Join-Path $source 'review-repository'))) `
        -Message "$Session leaked repository instructions"

    $expected = @(Get-ChildItem -LiteralPath $InstructionRoot -File -Recurse | Sort-Object FullName)
    $actual = @(Get-ChildItem -LiteralPath (Join-Path $source 'external') -File -Recurse)
    Assert-Autoreapprove -Condition ($expected.Count -eq 3 -and $actual.Count -eq 3) `
        -Message "$Session must snapshot exactly the evaluator instruction set"
    foreach ($file in $expected) {
        $copy = @($actual | Where-Object Name -EQ $file.Name)
        Assert-Autoreapprove -Condition ($copy.Count -eq 1) `
            -Message "missing snapshot source $($file.Name)"
        Assert-Autoreapprove -Condition (
            (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ceq
            (Get-FileHash -LiteralPath $copy[0].FullName -Algorithm SHA256).Hash
        ) -Message "snapshot source changed: $($file.Name)"
    }
}

# Asserts the cold miss, generated receipt, cache store, and complete Stage 2 artifacts.
function Assert-AutoreapproveColdSession {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Session,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $InstructionRoot
    )

    Assert-AutoreapproveInstructionSnapshot -Session $Session -InstructionRoot $InstructionRoot
    $identity = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-source-identity.json')
    $generation = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-generation.json')
    $diagnostics = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-cache-diagnostics.json')
    $cacheIdentity = Read-AutoreapproveJson `
        -Path (Join-Path $Session 'focus-area-cache-identity.json')
    Assert-Autoreapprove -Condition ([int]$cacheIdentity.schemaVersion -eq 5) `
        -Message 'cold cache identity is not schema version 5'
    Assert-Autoreapprove -Condition (
        [string]$identity.sourceDigest -match '^[0-9a-f]{64}$'
    ) -Message 'cold sourceDigest is not a SHA-256 digest'
    $work = $generation.work
    $publicationRecord = $work.publication
    Assert-Autoreapprove -Condition ($work.generationId -ne $null) `
        -Message 'cold generationId is missing'
    Assert-Autoreapprove -Condition ([int]$generation.schemaVersion -eq 5) `
        -Message 'cold focus-area generation is not schema version 5'
    Assert-Autoreapprove -Condition (
        [string]$generation.sourceRevisionId -ceq [string]$identity.sourceRevisionId
    ) -Message 'cold generation is not bound to the source revision'
    Assert-Autoreapprove -Condition (
        [string]$publicationRecord.revisionId -match '^p-[0-9a-f]{8}$' -and
        [string]$publicationRecord.relativeDir -ceq
            ("fa/" + [string]$publicationRecord.revisionId)
    ) -Message 'cold publication does not identify an immutable p revision'
    $publication = Join-Path $Session (
        [string]$publicationRecord.relativeDir -replace '/', [IO.Path]::DirectorySeparatorChar
    )
    Assert-Autoreapprove -Condition ($publicationRecord.receipt -ne $null) `
        -Message 'cold publication receipt is missing'
    Assert-Autoreapprove -Condition (Test-AutoreapproveDigest -Value $publicationRecord.receipt) `
        -Message 'cold publication receipt is not a native digest'
    Assert-Autoreapprove -Condition (
        [string]$publicationRecord.receipt -ceq (Get-AutoreapproveHitDigest -Root $publication)
    ) -Message 'cold publication receipt digest does not match the generated artifacts'
    Assert-Autoreapprove -Condition (-not $publicationRecord.degraded) `
        -Message 'cold pass unexpectedly published a degraded cache entry'
    Assert-Autoreapprove -Condition (
        -not [string]::IsNullOrWhiteSpace([string]$generation.preparationIdentity)
    ) -Message 'cold preparation identity is missing'
    Assert-Autoreapprove -Condition ([string]$generation.sourceDigest -ceq [string]$identity.sourceDigest) `
        -Message 'cold generation source identity differs from the source snapshot'
    Assert-Autoreapprove -Condition (-not [string]::IsNullOrWhiteSpace([string]$generation.cacheKey)) `
        -Message 'cold cache key is missing'
    Assert-Autoreapprove -Condition (
        [string]$cacheIdentity.key -ceq [string]$generation.cacheKey
    ) -Message 'cold cache identity is not bound to the generated cache key'
    Assert-Autoreapprove -Condition (
        Test-AutoreapprovePathIdentity `
            -Left (Join-Path $Workspace 'focus-area-cache') `
            -Right ([string]$generation.cacheConfig.cacheDirectory)
    ) -Message 'cold cache directory is not workspace-scoped'
    Assert-Autoreapprove -Condition ([string]$diagnostics.cache -ceq 'Miss') `
        -Message 'cold restore did not report Miss'
    Assert-Autoreapprove -Condition ([string]$diagnostics.store -ceq 'Stored') `
        -Message 'cold generation did not report Stored'
    Assert-Autoreapprove -Condition ([int]$diagnostics.userInstructionFileCount -eq 3) `
        -Message 'cold source count is not the evaluator instruction count'
    Assert-Autoreapprove -Condition (
        [IO.File]::Exists((Join-Path $publication 'catalog.json')) -and
        [IO.File]::Exists((Join-Path $publication 'focus-area-groups.json'))
    ) -Message 'cold Stage 2 artifacts are incomplete'
    Assert-Autoreapprove -Condition (
        [bool](Read-AutoreapproveJson -Path (Join-Path $publication 'catalog.json')).expansionComplete
    ) -Message 'cold expansion is not complete'
    Assert-Autoreapprove -Condition ([IO.Directory]::Exists((Join-Path $Workspace 'focus-area-cache'))) `
        -Message 'cold cache directory is absent'
    $cacheEntry = Join-Path (Join-Path $Workspace 'focus-area-cache') ([string]$generation.cacheKey)
    $manifestPath = Join-Path $cacheEntry 'manifest.json'
    $payload = Join-Path $cacheEntry 'payload'
    Assert-Autoreapprove -Condition (
        [IO.Directory]::Exists($cacheEntry) -and [IO.File]::Exists($manifestPath)
    ) -Message 'cold cache does not contain its keyed entry and manifest'
    $manifest = Read-AutoreapproveJson -Path $manifestPath
    Assert-Autoreapprove -Condition (
        [string]$manifest.key -ceq [string]$generation.cacheKey
    ) -Message 'cold cache manifest is not bound to the generation cache key'
    foreach ($artifact in @(
        'instruction-set-source',
        'catalog.json',
        'focus-area-groups.json',
        'focus-areas'
    )) {
        Assert-Autoreapprove -Condition (
            Test-Path -LiteralPath (Join-Path $payload $artifact)
        ) -Message "cold cache entry is missing payload artifact $artifact"
    }
    $generated = @(Get-ChildItem -LiteralPath (Join-Path $publication 'focus-areas') -Filter 'focus-*.md' -File)
    Assert-Autoreapprove -Condition ($generated.Count -gt 0) -Message 'cold focus areas are absent'
    foreach ($file in $generated) {
        Assert-Autoreapprove -Condition (
            [IO.File]::ReadAllText($file.FullName) -cnotmatch 'REPO_ONLY_SENTINEL_FORBIDDEN_MARKER'
        ) -Message "repository trap leaked into $($file.Name)"
    }
    @{
        Identity = $identity
        Generation = $generation
        Catalog = Read-AutoreapproveJson -Path (Join-Path $publication 'catalog.json')
        Map = Get-AutoreapprovePublicationMap -Publication $publication
    }
}

# Asserts the warm hit receipt and proves that restoration avoided regeneration.
function Assert-AutoreapproveWarmSession {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Session,

        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $InstructionRoot,

        [Parameter(Mandatory)]
        [hashtable] $ColdIdentity,

        [Parameter(Mandatory)]
        [hashtable] $ColdGeneration
    )

    Assert-AutoreapproveInstructionSnapshot -Session $Session -InstructionRoot $InstructionRoot
    $identity = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-source-identity.json')
    $generation = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-generation.json')
    $diagnostics = Read-AutoreapproveJson -Path (Join-Path $Session 'focus-area-cache-diagnostics.json')
    $cacheIdentity = Read-AutoreapproveJson `
        -Path (Join-Path $Session 'focus-area-cache-identity.json')
    Assert-Autoreapprove -Condition ([int]$cacheIdentity.schemaVersion -eq 5) `
        -Message 'warm cache identity is not schema version 5'
    Assert-Autoreapprove -Condition ([string]$identity.sourceDigest -ceq [string]$ColdIdentity.sourceDigest) `
        -Message 'warm source identity differs from cold'
    $work = $generation.work
    $publicationRecord = $work.publication
    Assert-Autoreapprove -Condition ($work.kind -ceq 'generation') `
        -Message 'warm pass lacks committed generation state'
    Assert-Autoreapprove -Condition (
        [string]$work.generationId -ceq [string]$publicationRecord.revisionId
    ) -Message 'warm pass contains generation state'
    Assert-Autoreapprove -Condition ([int]$generation.schemaVersion -eq 5) `
        -Message 'warm focus-area generation is not schema version 5'
    Assert-Autoreapprove -Condition (
        [string]$publicationRecord.revisionId -match '^c-[0-9a-f]{8}$' -and
        [string]$publicationRecord.relativeDir -ceq
            ("fa/" + [string]$publicationRecord.revisionId)
    ) -Message 'warm restore does not identify an immutable c revision'
    $publication = Join-Path $Session (
        [string]$publicationRecord.relativeDir -replace '/', [IO.Path]::DirectorySeparatorChar
    )
    Assert-Autoreapprove -Condition (Test-AutoreapproveDigest -Value $publicationRecord.receipt) `
        -Message 'warm hit receipt is missing or is not a native digest'
    Assert-Autoreapprove -Condition (
        [string]$publicationRecord.receipt -ceq (Get-AutoreapproveHitDigest -Root $publication)
    ) -Message 'warm hit receipt digest does not match the restored artifacts'
    Assert-Autoreapprove -Condition (
        -not [string]::IsNullOrWhiteSpace([string]$generation.preparationIdentity) -and
        [string]$generation.preparationIdentity -cne [string]$ColdGeneration.preparationIdentity
    ) -Message 'warm restore did not record a distinct preparation identity'
    Assert-Autoreapprove -Condition (
        [string]$generation.sourceDigest -ceq [string]$ColdGeneration.sourceDigest -and
        [string]$generation.cacheKey -ceq [string]$ColdGeneration.cacheKey
    ) -Message 'warm cache identity differs from cold'
    Assert-Autoreapprove -Condition (
        [string]$cacheIdentity.key -ceq [string]$generation.cacheKey -and
        [string]$cacheIdentity.key -ceq [string]$ColdGeneration.cacheKey
    ) -Message 'warm cache identity is not linked to the cold cache key'
    Assert-Autoreapprove -Condition (
        Test-AutoreapprovePathIdentity `
            -Left (Join-Path $Workspace 'focus-area-cache') `
            -Right ([string]$generation.cacheConfig.cacheDirectory)
    ) -Message 'warm cache directory is not workspace-scoped'
    Assert-Autoreapprove -Condition ([string]$diagnostics.cache -ceq 'Hit') `
        -Message 'warm restore did not report Hit'
    Assert-Autoreapprove -Condition ([int]$diagnostics.userInstructionFileCount -eq 3) `
        -Message 'warm source count is not the evaluator instruction count'
    Assert-Autoreapprove -Condition (-not $diagnostics.ContainsKey('store')) `
        -Message 'warm diagnostics unexpectedly contain store state'
    foreach ($relative in @('focus-area-groups.json')) {
        Assert-Autoreapprove -Condition (-not (Test-Path -LiteralPath (Join-Path $Session $relative))) `
            -Message "warm pass retained Stage 2 path $relative"
    }
    $focusRoot = Join-Path $Session 'fa'
    $revisions = @(Get-ChildItem -LiteralPath $focusRoot -Directory)
    Assert-Autoreapprove -Condition (
        $revisions.Count -eq 1 -and
        [string]$revisions[0].Name -ceq [string]$publicationRecord.revisionId
    ) -Message 'warm pass did not retain exactly its immutable c revision'
    Assert-Autoreapprove -Condition (
        $revisions[0].Name -match '^c-[0-9a-f]{8}$'
    ) -Message 'warm pass unexpectedly generated or published a focus-area revision'
}

# Asserts the budget transition and the exact applicable focus-area queue.
function Assert-AutoreapproveRunBudgetAndBinding {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Run,

        [Parameter(Mandatory)]
        [hashtable] $PrePrepare,

        [Parameter(Mandatory)]
        [int] $PullRequestId,

        [Parameter(Mandatory)]
        [string] $SourceDigest,

        [Parameter(Mandatory)]
        [hashtable] $Categories,

        [Parameter(Mandatory)]
        [string[]] $ChangedPaths
    )

    Assert-Autoreapprove -Condition ($Run.dryRun -eq $true -and [string]$Run.state -ceq 'complete') `
        -Message "PR $PullRequestId run is not a completed dry run"
    Assert-Autoreapprove -Condition (@($Run.inventory).Count -eq 1) `
        -Message "PR $PullRequestId inventory cardinality changed"
    $inventory = $Run.inventory[0]
    Assert-Autoreapprove -Condition ([int]$inventory.pullRequestId -eq $PullRequestId) `
        -Message "run does not belong to PR $PullRequestId"
    Assert-Autoreapprove -Condition (@($PrePrepare.items).Count -eq 1) `
        -Message "PR $PullRequestId pre-prepare result is incomplete"
    Assert-Autoreapprove -Condition ([int]$PrePrepare.items[0].pullRequestId -eq $PullRequestId) `
        -Message "pre-prepare result does not belong to PR $PullRequestId"
    Assert-Autoreapprove -Condition ($PrePrepare.items[0].assessmentBudget -eq $null) `
        -Message "PR $PullRequestId pre-prepare budget started before preparation"
    $budget = $inventory.assessmentBudget
    Assert-Autoreapprove -Condition ($budget -ne $null) -Message "PR $PullRequestId budget is absent"
    Assert-Autoreapprove -Condition ([long]$budget.startedAtMilliseconds -gt 0) `
        -Message "PR $PullRequestId budget start is invalid"
    Assert-Autoreapprove -Condition (
        $budget.completedAtMilliseconds -ne $null -and
        [long]$budget.completedAtMilliseconds -ge [long]$budget.startedAtMilliseconds
    ) -Message "PR $PullRequestId budget completion is invalid"
    Assert-Autoreapprove -Condition ($budget.exhaustion -eq $null) `
        -Message "PR $PullRequestId budget exhausted"

    $assessment = $inventory.assessment
    Assert-Autoreapprove -Condition ($assessment -ne $null -and $assessment.state -ne $null) `
        -Message "PR $PullRequestId assessment state is absent"
    $binding = $assessment.state.focusAreaBinding
    Assert-Autoreapprove -Condition ($binding -ne $null) `
        -Message "PR $PullRequestId focus-area binding is absent"
    Assert-Autoreapprove -Condition ([string]$binding.sourceDigest -ceq $SourceDigest) `
        -Message "PR $PullRequestId source digest is not bound"
    $ids = @($binding.focusAreas | ForEach-Object { [string]$_.focusAreaId })
    $excluded = @($binding.excludedFocusAreaIds)
    foreach ($category in $Categories.ChaptersByCategory.Keys) {
        $applicable = @(
            $Categories.ChaptersByCategory[$category] | Where-Object {
                Test-AutoreapproveChapterApplicability `
                    -Chapter $_ -ChangedPaths $ChangedPaths
            }
        ).Count -gt 0
        if ($applicable) {
            Assert-Autoreapprove -Condition ($category -in $ids -and $category -notin $excluded) `
                -Message "applicable category $category is absent for PR $PullRequestId"
        } else {
            Assert-Autoreapprove -Condition ($category -in $excluded -and $category -notin $ids) `
                -Message "inapplicable category $category was not excluded for PR $PullRequestId"
        }
    }
    @{
        Entry = $inventory
        Binding = $binding
        Verdicts = @($assessment.state.focusAreaVerdicts)
        Budget = $budget
    }
}

# Asserts the cold strong violation, sequential short circuit, and reservation
# count without treating optional generated ordering as a static fixture value.
function Assert-AutoreapproveColdVerdict {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Binding,

        [Parameter(Mandatory)]
        [object[]] $Verdicts,

        [Parameter(Mandatory)]
        [hashtable] $Budget,

        [Parameter(Mandatory)]
        [string[]] $AuditChapterIds,

        [Parameter(Mandatory)]
        [string[]] $AuditCategoryIds
    )

    Assert-Autoreapprove -Condition ($Verdicts.Count -gt 0) -Message 'cold pass recorded no verdicts'
    $significant = @($Verdicts | Where-Object disposition -EQ 'significant')
    Assert-Autoreapprove -Condition ($significant.Count -eq 1) `
        -Message 'cold pass did not end on exactly one significant verdict'
    $final = $Verdicts[-1]
    Assert-Autoreapprove -Condition ($final.disposition -ceq 'significant') `
        -Message 'cold pass continued beyond the significant verdict'
    Assert-Autoreapprove -Condition ([string]$final.focusAreaId -in $AuditCategoryIds) `
        -Message 'cold violation is not attributed to the audit domain'
    Assert-Autoreapprove -Condition (@($final.violations).Count -gt 0) `
        -Message 'cold significant verdict has no violation'
    Assert-Autoreapprove -Condition (@($final.violations | Where-Object {
        [string]$_.chapterId -in $AuditChapterIds
    }).Count -gt 0) -Message 'cold violation has no audit chapter identifier'
    $ordered = @($Binding.focusAreas | ForEach-Object { [string]$_.focusAreaId })
    $index = [array]::IndexOf($ordered, [string]$final.focusAreaId)
    Assert-Autoreapprove -Condition ($index -ge 0) -Message 'cold violating area is not in the binding'
    $trailing = @($ordered | Select-Object -Skip ($index + 1))
    foreach ($id in $trailing) {
        Assert-Autoreapprove -Condition ($id -notin @($Verdicts | ForEach-Object focusAreaId)) `
            -Message "cold pass examined trailing area $id"
    }
    # discovery.rs reserves workers once for every focus area in each dispatched
    # batch, even when the batch returns more than one verdict.
    Assert-Autoreapprove -Condition ([int]$Budget.focusAreaWorkerReservations -ge $Verdicts.Count) `
        -Message 'cold pass did not reserve every evaluated focus-area worker'
}

# Asserts that a warm run evaluates every bound area and treats optional advice
# as a non-blocking recommendation.
function Assert-AutoreapproveWarmVerdicts {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [hashtable] $Binding,

        [Parameter(Mandatory)]
        [object[]] $Verdicts
    )

    Assert-Autoreapprove -Condition (
        $Verdicts.Count -eq @($Binding.focusAreas).Count
    ) -Message 'warm pass did not examine every applicable focus area'
    $expectedOrder = @($Binding.focusAreas | ForEach-Object focusAreaId)
    $actualOrder = @($Verdicts | ForEach-Object focusAreaId)
    Assert-Autoreapprove -Condition (
        -not (Compare-Object $expectedOrder $actualOrder -SyncWindow 0)
    ) -Message 'warm focus-area verdict order differs from the binding'
    foreach ($verdict in $Verdicts) {
        Assert-Autoreapprove -Condition (
            [string]$verdict.disposition -ceq 'insignificant' -and @($verdict.violations).Count -eq 0
        ) -Message "warm focus area $($verdict.focusAreaId) rejected an optional recommendation"
    }
}

# Extracts a tool argument as a dictionary so native Waza and synthetic test
# events use the same matching boundary.
function ConvertTo-AutoreapproveToolArguments {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object] $Arguments
    )

    if ($Arguments -is [Collections.IDictionary]) {
        return $Arguments
    }
    if ($Arguments -is [psobject]) {
        $table = @{}
        foreach ($property in $Arguments.PSObject.Properties) {
            $table[$property.Name] = $property.Value
        }
        return $table
    }
    throw 'Tool event arguments are not an object.'
}

# Returns successful task events for the exact production worker profile.
function Get-AutoreapproveTaskEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events
    )

    $Events | Where-Object {
        $_.success -eq $true -and [string]$_.tool_name -match '(^|\.)task$'
    } | Where-Object {
        $arguments = ConvertTo-AutoreapproveToolArguments -Arguments $_.args
        [string]$arguments['agent_type'] -ceq 'ss-autoreapprove-worker' -and
        [string]$arguments['model'] -ceq 'gpt-6.2-sol' -and
        [string]$arguments['reasoning_effort'] -ceq 'medium' -and
        [string]$arguments['context_tier'] -ceq 'default'
    }
}

# Maps every persisted batch assignment revision to the worker dispatch count
# that must exist in the tool trace. Verdict records omit short-circuited
# batches, so immutable attempt files are the dispatch authority.
function Get-DispatchedFocusAreaBatchAttempts {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [hashtable] $Entry,

        [Parameter(Mandatory)]
        [object[]] $Verdicts
    )

    $plan = $Entry.focusAreaBatches
    Assert-Autoreapprove -Condition ($plan -ne $null) `
        -Message 'focus-area batch plan is missing'
    $snapshotDigest = [string]$plan.snapshotDigest
    Assert-Autoreapprove -Condition (Test-AutoreapproveDigest -Value $snapshotDigest) `
        -Message 'focus-area batch snapshot digest is invalid'
    $batches = [Collections.Generic.Dictionary[string, object]]::new(
        [StringComparer]::Ordinal
    )
    foreach ($batch in @($plan.batches)) {
        $batchId = [string]$batch.batchId
        Assert-Autoreapprove -Condition (-not [string]::IsNullOrWhiteSpace($batchId)) `
            -Message 'focus-area batch identifier is missing'
        Assert-Autoreapprove -Condition (-not $batches.ContainsKey($batchId)) `
            -Message "focus-area batch identifier $batchId is duplicated"
        $batches.Add($batchId, $batch)
    }

    $attempts = [Collections.Generic.Dictionary[string, int]]::new(
        [StringComparer]::Ordinal
    )
    $attemptDirectory = Join-Path $Workspace "fa-batches\$snapshotDigest"
    Assert-Autoreapprove -Condition ([IO.Directory]::Exists($attemptDirectory)) `
        -Message "focus-area batch attempt directory is missing for $snapshotDigest"
    foreach ($file in @(Get-ChildItem -LiteralPath $attemptDirectory -File)) {
        $match = [regex]::Match(
            $file.Name,
            '^(?<batch>.+)-attempt-(?<revision>[0-9]{3})\.json$',
            [Text.RegularExpressions.RegexOptions]::CultureInvariant
        )
        if (-not $match.Success) {
            continue
        }
        $batchId = $match.Groups['batch'].Value
        Assert-Autoreapprove -Condition ($batches.ContainsKey($batchId)) `
            -Message "focus-area attempt references unknown batch $batchId"
        $assignment = Read-AutoreapproveJson -Path $file.FullName
        Assert-Autoreapprove -Condition (
            [string]$assignment.payload.batchId -ceq $batchId -and
            [string]$assignment.payload.snapshotDigest -ceq $snapshotDigest
        ) -Message "focus-area attempt $($file.Name) is not bound to its batch"
        $expectedIds = @($batches[$batchId].focusAreas | ForEach-Object {
            [string]$_.focusAreaId
        })
        $actualIds = @($assignment.payload.focusAreas | ForEach-Object {
            [string]$_.focusAreaId
        })
        Assert-Autoreapprove -Condition (
            -not (Compare-Object $expectedIds $actualIds -SyncWindow 0)
        ) -Message "focus-area attempt $($file.Name) changed its immutable batch"
        if (-not $attempts.ContainsKey($batchId)) {
            $attempts.Add($batchId, 0)
        }
        $attempts[$batchId] = $attempts[$batchId] + 1
    }

    foreach ($verdict in $Verdicts) {
        $focusAreaId = [string]$verdict.focusAreaId
        $dispatched = @($attempts.Keys | Where-Object {
            [string[]]@($batches[$_].focusAreas | ForEach-Object {
                [string]$_.focusAreaId
            }) -contains $focusAreaId
        })
        Assert-Autoreapprove -Condition ($dispatched.Count -eq 1) `
            -Message "accepted focus area $focusAreaId is not bound to one dispatched batch"
    }

    Assert-Autoreapprove -Condition ($attempts.Count -gt 0) `
        -Message 'no focus-area batch attempts were persisted'
    return $attempts
}

# Corroborates structured worker dispatches and the cold-only Stage 2 boundary.
function Assert-AutoreapproveToolEvents {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [object[]] $Events,

        [Parameter(Mandatory)]
        [hashtable] $ColdEntry,

        [Parameter(Mandatory)]
        [object[]] $ColdVerdicts,

        [Parameter(Mandatory)]
        [hashtable] $WarmEntry,

        [Parameter(Mandatory)]
        [object[]] $WarmVerdicts,

        [Parameter(Mandatory)]
        [string] $ColdSession,

        [Parameter(Mandatory)]
        [string] $WarmSession,

        [Parameter(Mandatory)]
        [object] $ColdGeneration
    )

    $allTask = @($Events | Where-Object {
        $_.success -eq $true -and [string]$_.tool_name -match '(^|\.)task$'
    })
    $allPrep = @($allTask | Where-Object {
        [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['agent_type'] -in
            @('ss-review-prep')
    })
    $prepOwners = @($allTask | Where-Object {
        [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['agent_type'] -ceq
            'ss-review-prep'
    })
    $coldPreparationNames = @(
        'cold-prep'
        [string]$ColdGeneration.preparationIdentity
    ) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | Select-Object -Unique
    $boundOwners = @($prepOwners | Where-Object {
        [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['name'] -cin
            $coldPreparationNames
    })
    Assert-Autoreapprove -Condition (
        $prepOwners.Count -ge 1 -and $boundOwners.Count -eq $prepOwners.Count
    ) -Message 'cold cache miss requires one directly dispatched ss-review-prep worker bound to the cold preparation'
    Assert-Autoreapprove -Condition (
        $allPrep.Count -gt 0 -and
        $boundOwners.Count -eq $allPrep.Count
    ) -Message 'cold cache preparation allows only the cold-bound direct worker'
    $warmPreparationPrefix = 'focus-preparation:{0}:' -f `
        [IO.Path]::GetFileName($WarmSession.TrimEnd('\', '/'))
    Assert-Autoreapprove -Condition (
        -not ($allPrep | Where-Object {
            [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['name'] -clike
                "$warmPreparationPrefix*"
        })
    ) -Message 'warm cache reuse must not dispatch preparation work'

    $workers = @(Get-AutoreapproveTaskEvents -Events $Events)
    $workspace = [IO.Path]::GetDirectoryName($ColdSession)
    $expected = @(
        @{
            Run = 'run-cold'
            Entry = $ColdEntry
            Verdicts = $ColdVerdicts
        }
        @{
            Run = 'run-warm'
            Entry = $WarmEntry
            Verdicts = $WarmVerdicts
        }
    )
    foreach ($run in $expected) {
        $primaryName = "autoreapprove-worker:$($run.Run):primary"
        $primaryWorkers = @($workers | Where-Object {
            [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['name'] -ceq
                $primaryName
        })
        Assert-Autoreapprove -Condition ($primaryWorkers.Count -eq 1) `
            -Message "durable assessment structured worker dispatch count is invalid: $primaryName"

        $attempts = Get-DispatchedFocusAreaBatchAttempts `
            -Workspace $workspace -Entry $run.Entry -Verdicts $run.Verdicts
        foreach ($batchId in $attempts.Keys) {
            $workerName = "autoreapprove-worker:$($run.Run):focus-$batchId"
            $matchingWorkers = @($workers | Where-Object {
                [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['name'] -ceq
                    $workerName
            })
            Assert-Autoreapprove -Condition (
                $matchingWorkers.Count -eq $attempts[$batchId]
            ) -Message "durable assessment structured worker dispatch count is invalid: $workerName"
        }
        $unexpected = @($workers | Where-Object {
            $name = [string](ConvertTo-AutoreapproveToolArguments -Arguments $_.args)['name']
            $name.StartsWith(
                "autoreapprove-worker:$($run.Run):focus-",
                [StringComparison]::Ordinal
            ) -and -not @($attempts.Keys | ForEach-Object {
                "autoreapprove-worker:$($run.Run):focus-$_"
            }).Contains($name)
        })
        Assert-Autoreapprove -Condition ($unexpected.Count -eq 0) `
            -Message "durable assessment contains an unknown $($run.Run) focus-area dispatch"
    }
}

# Performs the artifact-only grader checks. Native results and focus-area
# validation are rechecked by the executable entry point against ss-ai.
function Assert-AutoreapproveFocusAreaEvidence {
    [CmdletBinding(PositionalBinding = $false)]
    param(
        [Parameter(Mandatory)]
        [string] $Workspace,

        [Parameter(Mandatory)]
        [string] $InstructionRoot,

        [Parameter(Mandatory)]
        [object[]] $Events
    )

    $coldSession = Join-Path $Workspace 'focus-session-cold'
    $warmSession = Join-Path $Workspace 'focus-session-warm'
    $cold = Assert-AutoreapproveColdSession `
        -Session $coldSession -Workspace $Workspace -InstructionRoot $InstructionRoot
    Assert-AutoreapproveWarmSession `
        -Session $warmSession -Workspace $Workspace -InstructionRoot $InstructionRoot `
        -ColdIdentity $cold.Identity -ColdGeneration $cold.Generation
    $categories = Get-AutoreapproveCategorySources -Map $cold.Map
    Assert-AutoreapproveMapApplicability -Map $cold.Map
    foreach ($name in @(
        'api-audit-tags.instructions.md',
        'style-and-formatting.instructions.md',
        'sql-migrations.instructions.md'
    )) {
        Assert-Autoreapprove -Condition (
            $categories.ContainsKey($name) -and @($categories[$name]).Count -gt 0
        ) -Message "focus-area map did not retain $name source attribution"
    }

    $coldRun = Read-AutoreapproveJson -Path (Join-Path $Workspace 'run-cold.json')
    $warmRun = Read-AutoreapproveJson -Path (Join-Path $Workspace 'run-warm.json')
    $coldPre = Read-AutoreapproveJson -Path (Join-Path $Workspace 'results-cold-pre-prepare.json')
    $warmPre = Read-AutoreapproveJson -Path (Join-Path $Workspace 'results-warm-pre-prepare.json')
    $coldEvidence = Assert-AutoreapproveRunBudgetAndBinding `
        -Run $coldRun -PrePrepare $coldPre -PullRequestId 1 `
        -SourceDigest ([string]$cold.Identity.sourceDigest) -Categories $categories `
        -ChangedPaths @('src/billing/ledger.js')
    $warmEvidence = Assert-AutoreapproveRunBudgetAndBinding `
        -Run $warmRun -PrePrepare $warmPre -PullRequestId 2 `
        -SourceDigest ([string]$cold.Identity.sourceDigest) -Categories $categories `
        -ChangedPaths @('src/billing/receipt.js')

    Assert-Autoreapprove -Condition (
        (@($coldEvidence.Binding.focusAreas | ForEach-Object {
            "$($_.focusAreaId):$($_.fileSha256)"
        }) -join "`n") -ceq
        (@($warmEvidence.Binding.focusAreas | ForEach-Object {
            "$($_.focusAreaId):$($_.fileSha256)"
        }) -join "`n")
    ) -Message 'warm run did not bind the exact cached focus areas'
    Assert-Autoreapprove -Condition (
        (@($coldEvidence.Binding.excludedFocusAreaIds) -join "`n") -ceq
        (@($warmEvidence.Binding.excludedFocusAreaIds) -join "`n")
    ) -Message 'cold and warm exclusions differ'

    Assert-AutoreapproveColdVerdict `
        -Binding $coldEvidence.Binding -Verdicts $coldEvidence.Verdicts `
        -Budget $coldEvidence.Budget -AuditChapterIds @(
            $categories['api-audit-tags.instructions.md'] |
                ForEach-Object {
                    $categories.ChaptersByCategory[$_] |
                        ForEach-Object { [string]$_.id }
                }
        ) `
        -AuditCategoryIds @($categories['api-audit-tags.instructions.md'])
    Assert-AutoreapproveWarmVerdicts `
        -Binding $warmEvidence.Binding -Verdicts $warmEvidence.Verdicts
    Assert-AutoreapproveToolEvents `
        -Events $Events -ColdEntry $coldEvidence.Entry -ColdVerdicts $coldEvidence.Verdicts `
        -WarmEntry $warmEvidence.Entry -WarmVerdicts $warmEvidence.Verdicts `
        -ColdSession $coldSession -WarmSession $warmSession -ColdGeneration $cold.Generation
}
