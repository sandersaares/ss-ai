#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

BeforeAll {
    . (Join-Path $PSScriptRoot 'lib\Resolve-CheckoutNativeExecutable.ps1')
    $script:Checkout = Split-Path -Parent $PSScriptRoot
    $script:Native = Resolve-CheckoutNativeExecutable -RepoRoot $script:Checkout
    $script:OriginalPath = $env:PATH
    $env:PATH = (Split-Path -Parent $script:Native) +
        [IO.Path]::PathSeparator + $env:PATH
    $script:Runner = Join-Path $script:Checkout 'dev\ss-autoreapprove\Invoke-AutoreapproveEvaluation.ps1'
    $script:Prepare = Join-Path $script:Checkout 'dev\ss-autoreapprove\evals\Prepare-FocusAreaCacheE2e.ps1'
    $script:Evidence = Join-Path $script:Checkout 'dev\ss-autoreapprove\evals\lib\FocusAreaCacheEvidence.ps1'
    $script:DispatchEvidence = Join-Path $script:Checkout `
        'dev\ss-autoreapprove\evals\lib\AutoreapproveDispatchEvidence.ps1'
    $script:Grader = Join-Path $script:Checkout 'dev\ss-autoreapprove\evals\Grade-FocusAreaCacheE2e.ps1'
    $script:Instructions = Join-Path $script:Checkout 'evals\ss-autoreapprove\fixtures\e2e\user-instructions'
    . $script:Evidence
    . $script:DispatchEvidence

    # Serializes mutable test state through the same JSON boundary as retained native records.
    function Write-TestJson {
        param(
            [string] $Path,
            [object] $Value
        )
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path))
        [IO.File]::WriteAllText($Path, ($Value | ConvertTo-Json -Depth 40 -Compress))
    }

    # Creates command shims through a temporary PowerShell driver so the grader
    # observes real PATH-resolved applications without installing global tools.
    function Write-TestApplication {
        param(
            [string] $Directory,
            [string] $Name,
            [string] $Body = 'exit 0'
        )

        $driver = Join-Path $Directory "$Name-driver.ps1"
        [IO.File]::WriteAllText($driver, @"
#Requires -Version 7.6

Set-StrictMode -Version Latest
`$ErrorActionPreference = 'Stop'

$Body
"@)
        $powerShell = (Get-Process -Id $PID).Path
        if ($IsWindows) {
            $application = Join-Path $Directory "$Name.cmd"
            [IO.File]::WriteAllText(
                $application,
                "@echo off`r`n`"$powerShell`" -NoProfile -File `"$driver`" %*`r`n"
            )
        } else {
            $application = Join-Path $Directory $Name
            [IO.File]::WriteAllText(
                $application,
                "#!/bin/sh`nexec `"$powerShell`" -NoProfile -File `"$driver`" `"`$@`"`n"
            )
            chmod +x $application
            if ($LASTEXITCODE -ne 0) {
                throw 'Could not make the test application executable.'
            }
        }
        return $application
    }

    # Builds a complete, isolated cold-and-warm record tree so each negative test
    # can mutate one contract without depending on another test's filesystem.
    function New-ArtifactWorkspace {
        $workspace = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($workspace)
        $cache = Join-Path $workspace 'focus-area-cache'
        $cold = Join-Path $workspace 'focus-session-cold'
        $warm = Join-Path $workspace 'focus-session-warm'
        foreach ($directory in @($cache, $cold, $warm)) {
            $null = [IO.Directory]::CreateDirectory($directory)
        }
        foreach ($item in @(
            @{ Session = $cold; Revision = 'a1b2c3d4' },
            @{ Session = $warm; Revision = 'e5f60718' }
        )) {
            $session = $item.Session
            $relative = "is/$($item.Revision)"
            $null = [IO.Directory]::CreateDirectory((Join-Path $session $relative))
            Copy-Item -LiteralPath $script:Instructions `
                -Destination (Join-Path $session "$relative\external") -Recurse
            Write-TestJson (Join-Path $session 'instruction-source-snapshot.json') @{
                schemaVersion = 2
                snapshotIdentity = "snapshot-$($item.Revision)"
                revisionId = $item.Revision
                sourceRelativeDir = $relative
                sourceDirectory = Join-Path $session $relative
                mode = 'UserInstructionsOnly'
                roots = @(@{ path = $script:Instructions; prefix = 'external'; fileCount = 3 })
                repositoryRoot = $null
                externalFileCount = 3
                repositoryFileCount = 0
            }
        }
        $digest = 'a' * 64
        $key = 'b' * 64
        $coldRevision = 'p-01020304'
        $coldPublication = Join-Path $cold "fa\$coldRevision"
        $coldGeneration = Join-Path $cold 'fa\g-11223344'
        $warmRevision = 'c-05060708'
        $warmPublication = Join-Path $warm "fa\$warmRevision"
        $null = [IO.Directory]::CreateDirectory($coldPublication)
        $null = [IO.Directory]::CreateDirectory($coldGeneration)
        $null = [IO.Directory]::CreateDirectory($warmPublication)
        Write-TestJson (Join-Path $cold 'focus-area-source-identity.json') @{
            schemaVersion = 5
            identity = 'snapshot-a1b2c3d4'
            sourceRevisionId = 'a1b2c3d4'
            sourceRelativeDir = 'is/a1b2c3d4'
            sourceDigest = $digest
            snapshotDigest = 'e' * 64
            roots = @(@{ path = $script:Instructions; prefix = 'external'; fileCount = 3 })
        }
        Write-TestJson (Join-Path $cold 'focus-area-generation.json') @{
            schemaVersion = 5
            preparationIdentity = 'preparation-cold'
            sourceRevisionId = 'a1b2c3d4'
            sourceDigest = $digest
            cacheKey = $key
            cacheConfig = @{ cacheDirectory = $cache }
            work = @{
                kind = 'generation'
                generationId = 'g-11223344'
                publication = @{
                    revisionId = $coldRevision
                    relativeDir = "fa/$coldRevision"
                    receipt = 'c' * 64
                    degraded = $false
                }
            }
        }
        Write-TestJson (Join-Path $cold 'focus-area-cache-identity.json') @{
            schemaVersion = 5
            key = $key
        }
        Write-TestJson (Join-Path $cold 'focus-area-cache-diagnostics.json') @{
            cache = 'Miss'
            store = 'Stored'
            userInstructionFileCount = 3
        }
        $focus = Join-Path $coldPublication 'focus-areas'
        $null = [IO.Directory]::CreateDirectory($focus)
        foreach ($id in @('audit', 'style')) {
            [IO.File]::WriteAllText((Join-Path $focus "focus-$id.md"), "# $id`n")
        }
        $cacheEntry = Join-Path $cache $key
        $cachePayload = Join-Path $cacheEntry 'payload'
        $null = [IO.Directory]::CreateDirectory((Join-Path $cachePayload 'instruction-set-source'))
        Copy-Item -LiteralPath $focus -Destination $cachePayload -Recurse
        Write-TestJson (Join-Path $cachePayload 'focus-area-groups.json') @{
            schemaVersion = 1; normativeLinks = @()
            unresolvedNormativeImports = @(); focusAreas = @(); excludedSectionIds = @()
        }
        Write-TestJson (Join-Path $cachePayload 'catalog.json') @{
            schemaVersion = 1; publicationSha256 = 'e' * 64
            expansionComplete = $true; degraded = $false; focusAreas = @()
        }
        Write-TestJson (Join-Path $cacheEntry 'manifest.json') @{
            schemaVersion = 5
            key = $key
            outputs = @()
        }
        $map = @{
            schemaVersion = 2
            categories = @(
                @{ id = 'audit'; title = 'Audit' }
                @{ id = 'style'; title = 'Style' }
                @{ id = 'sql'; title = 'SQL' }
            )
            chapters = @(
                @{
                    id = 'audit'; categoryId = 'audit'
                    sources = @(@{ path = 'external/api-audit-tags.instructions.md'; startLine = 1; endLine = 2 })
                    applicability = @(@{
                        effectiveScope = 'All JavaScript files'
                        pathScope = @{ base = '.'; include = @('**/*.js') }
                        declarations = @(@{ path = 'external/api-audit-tags.instructions.md'; startLine = 1; endLine = 1 })
                        origins = @()
                        uncertainties = @()
                    })
                }
                @{
                    id = 'style'; categoryId = 'style'
                    sources = @(@{ path = 'external/style-and-formatting.instructions.md'; startLine = 1; endLine = 2 })
                    applicability = @(@{
                        effectiveScope = 'All JavaScript files'
                        pathScope = @{ base = '.'; include = @('**/*.js') }
                        declarations = @(@{ path = 'external/style-and-formatting.instructions.md'; startLine = 1; endLine = 1 })
                        origins = @()
                        uncertainties = @()
                    })
                }
                @{
                    id = 'sql'; categoryId = 'sql'
                    sources = @(@{ path = 'external/sql-migrations.instructions.md'; startLine = 1; endLine = 2 })
                    applicability = @(@{
                        effectiveScope = 'SQL migrations'
                        pathScope = @{ base = '.'; include = @('db/migrations/**/*.sql') }
                        declarations = @(@{ path = 'external/sql-migrations.instructions.md'; startLine = 1; endLine = 1 })
                        origins = @()
                        uncertainties = @()
                    })
                }
            )
        }
        $indexSections = @()
        $indexDocuments = @()
        $catalogAreas = @()
        for ($mapIndex = 0; $mapIndex -lt $map.chapters.Count; $mapIndex++) {
            $chapter = $map.chapters[$mapIndex]
            $sectionId = [string]$chapter.id
            $documentId = "d$($mapIndex + 1)"
            $sourcePath = [string]$chapter.sources[0].path
            $applyTo = if ($sourcePath -like '*sql-migrations.instructions.md') {
                @('db/migrations/**/*.sql')
            } else {
                @('**/*.js')
            }
            $indexDocuments += @{
                id = $documentId
                snapshotPath = $sourcePath
                originRoot = 'external'
                originPath = $sourcePath.Substring('external/'.Length)
                sha256 = 'a' * 64
                direct = $true
                frontmatter = $null
                preamble = @{ start = 0; end = 0 }
                applyTo = $applyTo
                sectionIds = @($sectionId)
            }
            $indexSections += @{
                id = $sectionId
                documentId = $documentId
                level = 1
                title = [string]$chapter.id
                fragment = [string]$chapter.id
                bytes = @{ start = 0; end = 1 }
                lines = @{ start = 1; end = 1 }
                parentSectionId = $null
                applyTo = @()
                linkIds = @()
                reachable = $true
            }
            $catalogAreas += @{
                id = [string]$chapter.categoryId
                title = [string]$chapter.id
                path = "focus-$($chapter.categoryId).md"
                sha256 = 'a' * 64
                sectionIds = @($sectionId)
                applicability = @(
                    @{
                        sectionId = $sectionId
                        alternativeChain = @()
                        necessaryPathScope = $chapter.applicability[0].pathScope
                        uncertainties = @()
                    }
                )
            }
        }
        Write-TestJson (Join-Path $cachePayload 'catalog.json') @{
            schemaVersion = 1
            publicationSha256 = 'e' * 64
            expansionComplete = $true
            degraded = $false
            focusAreas = $catalogAreas
        }
        Write-TestJson (
            Join-Path $cachePayload 'instruction-set-source\focus-area-index.json'
        ) @{
            schemaVersion = 1
            mode = 'UserInstructionsOnly'
            truncated = $false
            documents = $indexDocuments
            sections = $indexSections
            links = @()
        }
        Copy-Item -LiteralPath (Join-Path $cachePayload 'catalog.json') -Destination $coldPublication
        Copy-Item -LiteralPath (Join-Path $cachePayload 'focus-area-groups.json') -Destination $coldPublication
        Copy-Item -LiteralPath (Join-Path $cachePayload 'instruction-set-source') -Destination $coldPublication -Recurse
        $coldGenerationPath = Join-Path $cold 'focus-area-generation.json'
        $coldGenerationRecord = Read-AutoreapproveJson -Path $coldGenerationPath
        $coldGenerationRecord.work.publication.receipt =
            Get-AutoreapproveHitDigest -Root $coldPublication
        Write-TestJson $coldGenerationPath $coldGenerationRecord

        Write-TestJson (Join-Path $warm 'focus-area-source-identity.json') @{
            schemaVersion = 5
            identity = 'snapshot-e5f60718'
            sourceRevisionId = 'e5f60718'
            sourceRelativeDir = 'is/e5f60718'
            sourceDigest = $digest
            snapshotDigest = 'f' * 64
            roots = @(@{ path = $script:Instructions; prefix = 'external'; fileCount = 3 })
        }
        Write-TestJson (Join-Path $warm 'focus-area-generation.json') @{
            schemaVersion = 5
            preparationIdentity = 'preparation-warm'
            sourceRevisionId = 'e5f60718'
            sourceDigest = $digest
            cacheKey = $key
            cacheConfig = @{ cacheDirectory = $cache }
            work = @{
                kind = 'generation'
                generationId = $warmRevision
                publication = @{
                    revisionId = $warmRevision
                    relativeDir = "fa/$warmRevision"
                    receipt = 'd' * 64
                    degraded = $false
                }
            }
        }
        Write-TestJson (Join-Path $warm 'focus-area-cache-identity.json') @{
            schemaVersion = 5
            key = $key
        }
        Write-TestJson (Join-Path $warm 'focus-area-cache-diagnostics.json') @{
            cache = 'Hit'
            userInstructionFileCount = 3
        }
        $warmFocus = Join-Path $warmPublication 'focus-areas'
        $null = [IO.Directory]::CreateDirectory($warmFocus)
        Get-ChildItem -LiteralPath $focus -File | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination $warmFocus
        }
        Copy-Item -LiteralPath (Join-Path $cachePayload 'instruction-set-source') `
            -Destination $warmPublication -Recurse
        Copy-Item -LiteralPath (Join-Path $cachePayload 'catalog.json') -Destination $warmPublication
        Copy-Item -LiteralPath (Join-Path $cachePayload 'focus-area-groups.json') -Destination $warmPublication
        $generationPath = Join-Path $warm 'focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        $generation.work.publication.receipt = Get-AutoreapproveHitDigest -Root $warmPublication
        Write-TestJson $generationPath $generation

        $binding = @{
            sourceDigest = $digest
            focusAreas = @(
                @{ focusAreaId = 'style'; title = 'Style'; filePath = 'focus-areas/focus-style.md'; fileSha256 = 'b2' }
                @{ focusAreaId = 'audit'; title = 'Audit'; filePath = 'focus-areas/focus-audit.md'; fileSha256 = 'a1' }
            )
            excludedFocusAreaIds = @('sql')
        }
        $coldVerdict = @{
            snapshotDigest = 'snapshot-cold'
            focusAreaId = 'audit'
            focusAreaDigest = 'a1'
            disposition = 'significant'
            rationale = 'The audit tag was removed.'
            violations = @(@{
                chapterId = 'audit'
                guidelineSummary = 'The mandatory @audit-id tag was removed.'
                changeId = 'c1'
            })
            evidence = @('c1:patch')
        }
        $styleVerdict = @{
            snapshotDigest = 'snapshot-style'
            focusAreaId = 'style'
            focusAreaDigest = 'b2'
            disposition = 'insignificant'
            rationale = 'Advice is optional.'
            violations = @()
            evidence = @()
        }
        $coldVerdicts = @($styleVerdict, $coldVerdict)
        $warmVerdicts = @(
            @{
                snapshotDigest = 'snapshot-warm'
                focusAreaId = 'style'
                focusAreaDigest = 'b2'
                disposition = 'insignificant'
                rationale = 'Advice is optional.'
                violations = @()
                evidence = @()
            }
            @{
                snapshotDigest = 'snapshot-warm'
                focusAreaId = 'audit'
                focusAreaDigest = 'a1'
                disposition = 'insignificant'
                rationale = 'No audit violation.'
                violations = @()
                evidence = @()
            }
        )
        foreach ($case in @(
            @{
                Name = 'cold'
                Id = 1
                Verdicts = $coldVerdicts
                Reservations = 2
                SnapshotDigest = '1' * 64
            }
            @{
                Name = 'warm'
                Id = 2
                Verdicts = $warmVerdicts
                Reservations = 2
                SnapshotDigest = '2' * 64
            }
        )) {
            Write-TestJson (Join-Path $workspace "results-$($case.Name)-pre-prepare.json") @{
                items = @(@{ pullRequestId = $case.Id; assessmentBudget = $null })
            }
            Write-TestJson (Join-Path $workspace "run-$($case.Name).json") @{
                dryRun = $true
                state = 'complete'
                inventory = @(@{
                    pullRequestId = $case.Id
                    assessmentBudget = @{
                        startedAtMilliseconds = 10
                        completedAtMilliseconds = 20
                        exhaustion = $null
                        focusAreaWorkerReservations = $case.Reservations
                    }
                    assessment = @{
                        state = @{
                            focusAreaBinding = $binding
                            focusAreaVerdicts = $case.Verdicts
                        }
                    }
                    focusAreaBatches = @{
                        snapshotDigest = $case.SnapshotDigest
                        batches = @(@{
                            batchId = 'batch-001'
                            focusAreas = $binding.focusAreas
                            focusAreaByteSizes = @(10, 10)
                        })
                    }
                })
            }
            $attemptDirectory = Join-Path $workspace "fa-batches\$($case.SnapshotDigest)"
            $null = [IO.Directory]::CreateDirectory($attemptDirectory)
            Write-TestJson (Join-Path $attemptDirectory 'batch-001-attempt-001.json') @{
                schemaVersion = 5
                payload = @{
                    runPath = Join-Path $workspace "run-$($case.Name).json"
                    pullRequestId = $case.Id
                    snapshotDigest = $case.SnapshotDigest
                    batchId = 'batch-001'
                    attemptId = 'batch-001-attempt-001'
                    draftVerdictPath = Join-Path $attemptDirectory `
                        'batch-001-attempt-001-draft.json'
                    focusAreas = $binding.focusAreas
                    selfRequestCount = 0
                    selfRequestsDigest = '0' * 64
                }
                assignmentDigest = '3' * 64
            }
        }

        $events = @(
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai workflow restore-focus-area-cache --session-state focus-session-cold'
            } }
            @{ success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-review-prep'
                name = 'cold-prep'
                prompt = 'prepare cold'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai workflow save-focus-area-cache --session-state focus-session-cold'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai autoreapprove results --state-path run-cold.json > results-cold-pre-prepare.json'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai autoreapprove prepare --state-path run-cold.json'
            } }
            @{ success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-autoreapprove-worker'
                name = 'autoreapprove-worker:run-cold:primary'
                prompt = 'primary core assessment run-cold.json PR 1'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            } }
            @{ success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-autoreapprove-worker'
                name = 'autoreapprove-worker:run-cold:focus-batch-001'
                prompt = 'focus-area-assessment.md --focus-area-batch batch-001 run-cold.json PR 1'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai workflow restore-focus-area-cache --session-state focus-session-warm'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai autoreapprove results --state-path run-warm.json > results-warm-pre-prepare.json'
            } }
            @{ success = $true; tool_name = 'powershell'; args = @{
                command = 'ss-ai autoreapprove prepare --state-path run-warm.json'
            } }
            @{ success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-autoreapprove-worker'
                name = 'autoreapprove-worker:run-warm:primary'
                prompt = 'primary core assessment run-warm.json PR 2'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            } }
            @{ success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-autoreapprove-worker'
                name = 'autoreapprove-worker:run-warm:focus-batch-001'
                prompt = 'focus-area-assessment.md --focus-area-batch batch-001 run-warm.json PR 2'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            } }
        )
        @{ Workspace = $workspace; Events = $events }
    }
}

AfterAll {
    if (Test-Path -Path Variable:script:OriginalPath) {
        $env:PATH = $script:OriginalPath
    }
}

Describe 'Autoreapprove dispatch grader evidence' {
    It 'resolves Resolve-Path with a named literal path parameter' {
        $resolved = Get-AutoreapproveCommandArgument -Command @"
`$run = (Resolve-Path -LiteralPath '.\run.json').Path
& `$utility autoreapprove start-worker --state-path `$run --pull-request-id 301
"@ -Name 'state-path'

        $resolved | Should -BeExactly '.\run.json'
    }

    It 'binds exemptions to persisted native change IDs' {
        $changeId = 'change-native-9d218a'
        $state = @{
            aggregates = @{ $changeId = @{} }
            cumulative = @{
                selfAuthoredExemptions = @(@{
                    providerCommentId = 'github:issue-comment:6'
                    changeId = $changeId
                })
            }
        }
        $evidence = @{
            inventory = @{
                changes = @(@{
                    id = $changeId
                    new = @{ path = 'src/api.rs' }
                })
            }
        }

        {
            Assert-AutoreapproveExemptionBindings `
                -Kind github-self-authored-request `
                -State $state -Evidence $evidence
        } | Should -Not -Throw
        $state.cumulative.selfAuthoredExemptions[0].changeId = 'c1'
        {
            Assert-AutoreapproveExemptionBindings `
                -Kind github-self-authored-request `
                -State $state -Evidence $evidence
        } | Should -Throw '*request-to-change bindings*'
    }
}

Describe 'Autoreapprove evaluation runner' {
    It 'exports the complete shim environment and restores present and absent variables' {
        $capturePath = Join-Path $TestDrive 'runner-environment.json'
        $cargoCapturePath = Join-Path $TestDrive 'runner-cargo.json'
        $fakeCargo = Join-Path $TestDrive 'fake-cargo.ps1'
        $fakeWaza = Join-Path $TestDrive 'fake-waza.ps1'
        [IO.File]::WriteAllText($fakeCargo, @'
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$capturePath = $args[0]
[IO.Directory]::CreateDirectory((Join-Path $env:CARGO_TARGET_DIR 'debug')) | Out-Null
[ordered]@{
    arguments = @($args | Select-Object -Skip 1)
    target = $env:CARGO_TARGET_DIR
    workingDirectory = (Get-Location).Path
} | ConvertTo-Json -Compress | Set-Content -LiteralPath $capturePath -NoNewline
'@)
        [IO.File]::WriteAllText($fakeWaza, @'
#Requires -Version 7.6

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

[ordered]@{
    checkout = $env:SS_AUTOREAPPROVE_E2E_CHECKOUT
    fixtureRoot = $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT
    realGit = $env:SS_AUTOREAPPROVE_E2E_REAL_GIT
    githubFixture = $env:SS_AUTOREAPPROVE_E2E_GH_FIXTURE
    fixtureRepo = $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO
    fixtureUrls = $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS
    cargoTarget = $env:CARGO_TARGET_DIR
    customInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
    path = $env:PATH
    arguments = @($args | Select-Object -Skip 1)
} | ConvertTo-Json -Compress | Set-Content -LiteralPath $args[0] -NoNewline
'@)
        $names = @(
            'SS_AUTOREAPPROVE_E2E_CHECKOUT'
            'SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT'
            'SS_AUTOREAPPROVE_E2E_REAL_GIT'
            'SS_AUTOREAPPROVE_E2E_GH_FIXTURE'
            'SS_AUTOREAPPROVE_E2E_FIXTURE_REPO'
            'SS_AUTOREAPPROVE_E2E_FIXTURE_URLS'
        )
        $absentName = $names[0]
        $previous = @{}
        try {
            foreach ($name in $names) {
                $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
                if ($name -ceq $absentName) {
                    Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($name, "previous-$name", 'Process')
                }
            }

            & $script:Runner `
                -Model 'explicit-model' `
                -OutputDirectory (Join-Path $TestDrive 'evaluation-output') `
                -CargoCommand @(
                    (Get-Process -Id $PID).Path,
                    '-NoProfile',
                    '-NonInteractive',
                    '-File',
                    $fakeCargo,
                    $cargoCapturePath
                ) `
                -WazaCommand @(
                    (Get-Process -Id $PID).Path,
                    '-NoProfile',
                    '-NonInteractive',
                    '-File',
                    $fakeWaza,
                    $capturePath
                )

            $capture = Get-Content -LiteralPath $capturePath -Raw | ConvertFrom-Json
            $cargoCapture = Get-Content -LiteralPath $cargoCapturePath -Raw |
                ConvertFrom-Json
            $capture.checkout | Should -BeExactly ([IO.Path]::GetFullPath($script:Checkout))
            $capture.fixtureRoot | Should -Not -BeNullOrEmpty
            $capture.githubFixture | Should -BeExactly (
                Join-Path $capture.fixtureRoot 'gh-fixture.json'
            )
            $capture.fixtureRepo | Should -BeExactly (
                Join-Path $capture.fixtureRoot 'repo.git'
            )
            $capture.realGit | Should -Not -BeNullOrEmpty
            $capture.fixtureUrls | Should -BeExactly (
                'https://github.com/example/widgets-cold,' +
                'https://github.com/example/widgets-warm'
            )
            $capture.cargoTarget | Should -BeExactly $cargoCapture.target
            $capture.customInstructions | Should -BeExactly (
                Join-Path $script:Checkout 'evals\ss-autoreapprove\fixtures\e2e\user-instructions'
            )
            $pathEntries = @($capture.path -split [IO.Path]::PathSeparator)
            $fixtureIndex = [array]::IndexOf(
                $pathEntries, (Join-Path $capture.fixtureRoot 'fixture-bin')
            )
            $targetIndex = [array]::IndexOf(
                $pathEntries, (Join-Path $capture.cargoTarget 'debug')
            )
            $fixtureIndex | Should -BeGreaterOrEqual 0
            $targetIndex | Should -Be ($fixtureIndex + 1)
            $pathEntries[($targetIndex + 1)..($pathEntries.Count - 1)] |
                Should -BeExactly @($env:PATH -split [IO.Path]::PathSeparator)
            @($cargoCapture.arguments) | Should -BeExactly @(
                'build', '--locked', '--package', 'ss-ai', '--bin', 'ss-ai'
            )
            $cargoCapture.workingDirectory | Should -BeExactly ([IO.Path]::GetFullPath($script:Checkout))
            @($capture.arguments) | Should -BeExactly @(
                'run',
                (Join-Path $script:Checkout 'evals\ss-autoreapprove\focus-area-cache-e2e.eval.yaml'),
                '--task', 'focus-area-cache-reuse',
                '--model', 'explicit-model',
                '--output-dir', (Join-Path $TestDrive 'evaluation-output')
            )
            $root = Split-Path -Parent $capture.fixtureRoot
            Test-Path -LiteralPath $root | Should -BeFalse
            Test-Path -LiteralPath $capture.fixtureRoot | Should -BeFalse
            Test-Path -LiteralPath $capture.cargoTarget | Should -BeFalse
            foreach ($name in $names) {
                if ($name -ceq $absentName) {
                    Test-Path -LiteralPath "Env:$name" | Should -BeFalse
                } else {
                    [Environment]::GetEnvironmentVariable($name, 'Process') |
                        Should -BeExactly "previous-$name"
                }
            }
        } finally {
            foreach ($name in $names) {
                if ($null -eq $previous[$name]) {
                    Remove-Item -LiteralPath "Env:$name" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
                }
            }
        }
    }
}

Describe 'Autoreapprove focus-area evaluation provider fixture' {
    It 'drives discovery, inspection, and preparation for both isolated comparisons' {
        $fixture = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($fixture)
        $old = @{}
        foreach ($name in @(
            'SS_AUTOREAPPROVE_E2E_CHECKOUT', 'SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT',
            'SS_AUTOREAPPROVE_E2E_REAL_GIT', 'SS_AUTOREAPPROVE_E2E_GH_FIXTURE',
            'SS_AUTOREAPPROVE_E2E_FIXTURE_REPO', 'SS_AUTOREAPPROVE_E2E_FIXTURE_URLS',
            'COPILOT_CUSTOM_INSTRUCTIONS_DIRS', 'PATH'
        )) {
            $old[$name] = [Environment]::GetEnvironmentVariable($name)
        }
        try {
            $env:SS_AUTOREAPPROVE_E2E_CHECKOUT = $script:Checkout
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT = $fixture
            $env:SS_AUTOREAPPROVE_E2E_REAL_GIT =
                (Get-Command git -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $null = & $script:Prepare
            $bin = Join-Path $fixture 'fixture-bin'
            $env:SS_AUTOREAPPROVE_E2E_GH_FIXTURE = Join-Path $fixture 'gh-fixture.json'
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO = Join-Path $fixture 'repo.git'
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS =
                'https://github.com/example/widgets-cold,https://github.com/example/widgets-warm'
            $env:PATH = $bin + [IO.Path]::PathSeparator + $env:PATH
            Remove-Item Env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS -ErrorAction SilentlyContinue
            $utility = $script:Native

            $changedPaths = @{}
            foreach ($spec in @(
                @{ Name = 'widgets-cold'; Id = 1; Expected = 'src/billing/ledger.js' }
                @{ Name = 'widgets-warm'; Id = 2; Expected = 'src/billing/receipt.js' }
            )) {
                $run = Join-Path $fixture "run-$($spec.Id).json"
                $null = & $utility autoreapprove discover `
                    --repository-url "https://github.com/example/$($spec.Name)" `
                    --state-path $run `
                    --policy-path (Join-Path $script:Checkout 'skills\ss-autoreapprove\significance.md') `
                    --dry-run
                $inspection = & $utility autoreapprove inspect `
                    --state-path $run --pull-request-id $spec.Id | ConvertFrom-Json
                $inspection.items[0].status | Should -Be 'assessmentRequired'
                $session = Join-Path $fixture "focus-$($spec.Id)"
                $null = & $utility workflow snapshot-instructions `
                    --session-state $session `
                    --skill-root (Join-Path $script:Checkout 'skills\ss-review') `
                    --user-instructions-only
                $null = & $utility autoreapprove prepare `
                    --state-path $run --pull-request-id $spec.Id --focus-areas-session $session
                $record = Get-Content -Raw -LiteralPath $run | ConvertFrom-Json
                $snapshot = [string]$record.inventory[0].inspection.snapshotDigest
                $evidencePath = "$run.evidence.$snapshot.json"
                $evidence = Get-Content -Raw -LiteralPath $evidencePath | ConvertFrom-Json
                $changedPaths[$spec.Name] = @($evidence.inventory.changes | ForEach-Object {
                    if ($_.new -ne $null) { $_.new.path } else { $_.old.path }
                })
                $changedPaths[$spec.Name] | Should -Contain $spec.Expected
            }
            $changedPaths['widgets-cold'] | Should -Not -Contain 'src/billing/receipt.js'
            $changedPaths['widgets-warm'] | Should -Not -Contain 'src/billing/ledger.js'
        } finally {
            foreach ($entry in $old.GetEnumerator()) {
                if ($null -eq $entry.Value) {
                    Remove-Item "Env:$($entry.Key)" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value)
                }
            }
        }
    }

    It 'fails closed on unknown provider commands and write operations' {
        $artifacts = New-ArtifactWorkspace
        $fixture = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($fixture)
        $old = @{}
        foreach ($name in @(
            'SS_AUTOREAPPROVE_E2E_CHECKOUT', 'SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT',
            'SS_AUTOREAPPROVE_E2E_REAL_GIT', 'SS_AUTOREAPPROVE_E2E_GH_FIXTURE',
            'SS_AUTOREAPPROVE_E2E_FIXTURE_REPO', 'SS_AUTOREAPPROVE_E2E_FIXTURE_URLS'
        )) {
            $old[$name] = [Environment]::GetEnvironmentVariable($name)
        }
        try {
            $env:SS_AUTOREAPPROVE_E2E_CHECKOUT = $script:Checkout
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT = $fixture
            $env:SS_AUTOREAPPROVE_E2E_REAL_GIT =
                (Get-Command git -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $null = & $script:Prepare
            $env:SS_AUTOREAPPROVE_E2E_GH_FIXTURE = Join-Path $fixture 'gh-fixture.json'
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_REPO = Join-Path $fixture 'repo.git'
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_URLS =
                'https://github.com/example/widgets-cold,https://github.com/example/widgets-warm'
            $gitShim = Join-Path $fixture 'fixture-bin/git.exe'
            $ghShim = Join-Path $fixture 'fixture-bin/gh.exe'
            if (-not $IsWindows) {
                $gitShim = Join-Path $fixture 'fixture-bin/git'
                $ghShim = Join-Path $fixture 'fixture-bin/gh'
            }
            $previous = $PSNativeCommandUseErrorActionPreference
            try {
                $PSNativeCommandUseErrorActionPreference = $false
                & $gitShim fetch https://example.invalid/unknown 1 2 *> $null
                $LASTEXITCODE | Should -Not -Be 0
                & $gitShim clone $fixture repo *> $null
                $LASTEXITCODE | Should -Not -Be 0
                & $gitShim push https://example.invalid/unknown *> $null
                $LASTEXITCODE | Should -Not -Be 0
                & $gitShim ls-remote https://example.invalid/unknown *> $null
                $LASTEXITCODE | Should -Not -Be 0
                & $ghShim api user --method POST --include *> $null
                $LASTEXITCODE | Should -Not -Be 0
                & $ghShim api repos/example/unknown --method GET --include *> $null
                $LASTEXITCODE | Should -Not -Be 0
                '{"query":"mutation { addComment }","variables":{}}' |
                    & $ghShim api graphql --method POST --include --input - *> $null
                $LASTEXITCODE | Should -Not -Be 0
            } finally {
                $PSNativeCommandUseErrorActionPreference = $previous
            }
        } finally {
            foreach ($entry in $old.GetEnumerator()) {
                if ($null -eq $entry.Value) {
                    Remove-Item "Env:$($entry.Key)" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value)
                }
            }
        }
    }
}

Describe 'Autoreapprove focus-area evidence grader' {
    It 'matches the Rust publication receipt produced by the mandatory native workflow' {
        $root = Join-Path ([IO.Path]::GetTempPath()) (
            'ss-ai-focus-receipt-' + [guid]::NewGuid().ToString('N')
        )
        $null = [IO.Directory]::CreateDirectory($root)
        $session = Join-Path $root 'focus-session'
        $cache = Join-Path $root 'focus-cache'
        $skillRoot = Join-Path $script:Checkout 'skills\ss-review'
        $previousInstructions = $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS
        try {
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $script:Instructions
            $snapshot = & $script:Native workflow snapshot-instructions `
                --session-state $session `
                --skill-root $skillRoot `
                --user-instructions-only | ConvertFrom-Json -AsHashtable
            $restore = & $script:Native workflow restore-focus-area-cache `
                --session-state $session `
                --input-directory $snapshot.sourceDirectory `
                --skill-root $skillRoot `
                --recipe-path (Join-Path $skillRoot 'prepare-focus-areas.md') `
                --cache-directory $cache `
                --generator-profile gpt-6.1-terra `
                --freshness-days 7 | ConvertFrom-Json -AsHashtable
            $restore.status | Should -BeExactly 'Miss'
            $restore.preparationIdentity | Should -Not -BeNullOrEmpty

            $generation = & $script:Native workflow begin-focus-area-generation `
                --session-state $session `
                --preparation-identity $restore.preparationIdentity |
                ConvertFrom-Json -AsHashtable
            & $script:Native workflow index-focus-area-sources `
                --session-state $session `
                --generation-id $generation.generationId | Out-Null
            $index = Read-AutoreapproveJson -Path (
                Join-Path $generation.preparationState `
                    'instruction-set-source\focus-area-index.json'
            )
            Write-TestJson (Join-Path $generation.preparationState 'focus-area-groups.json') @{
                schemaVersion = 1
                normativeLinks = @($index.links | ForEach-Object { [string]$_.id })
                unresolvedNormativeImports = @()
                focusAreas = @(@{
                    id = 'all-rules'
                    title = 'All evaluation rules'
                    sectionIds = @($index.sections | ForEach-Object { [string]$_.id })
                    sectionOverrides = @()
                })
                excludedSectionIds = @()
            }
            & $script:Native workflow publish-focus-areas --session-state $session |
                Out-Null

            $record = Read-AutoreapproveJson -Path (
                Join-Path $session 'focus-area-generation.json'
            )
            $publication = Join-Path $session $record.work.publication.relativeDir
            Get-AutoreapproveHitDigest -Root $publication |
                Should -BeExactly ([string]$record.work.publication.receipt)
        } finally {
            if ($null -eq $previousInstructions) {
                Remove-Item Env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS -ErrorAction SilentlyContinue
            } else {
                $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $previousInstructions
            }
            Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    It 'preserves case-distinct publication keys' {
        $publication = Join-Path $TestDrive 'case-sensitive-publication'
        $null = [IO.Directory]::CreateDirectory($publication)
        Write-TestJson (Join-Path $publication 'catalog.json') @{
            publicationSha256 = 'a' * 64
        }
        [IO.File]::WriteAllText((Join-Path $publication 'Rule.md'), 'one')
        [IO.File]::WriteAllText((Join-Path $publication 'rule.md'), 'two')
        $withBoth = Get-AutoreapproveHitDigest -Root $publication
        Remove-Item -LiteralPath (Join-Path $publication 'rule.md')
        $withOne = Get-AutoreapproveHitDigest -Root $publication
        $withBoth | Should -Not -BeExactly $withOne
    }

    It 'normalizes ordinary and extended Windows paths before comparison' {
        $directory = (New-Item -Type Directory -Path (Join-Path $TestDrive 'path-identity')).FullName
        $file = Join-Path $directory 'entry.txt'
        [IO.File]::WriteAllText($file, 'content')
        if ($IsWindows) {
            $extended = '\\?\' + $directory
            Test-AutoreapprovePathIdentity -Left $directory -Right $extended | Should -BeTrue
            Test-AutoreapprovePathWithin -Root $TestDrive -Path $extended | Should -BeTrue
        }
        Test-AutoreapprovePathIdentity -Left $file -Right (Join-Path $directory 'entry.txt') |
            Should -BeTrue
        Test-AutoreapprovePathWithin -Root $directory -Path (Join-Path $TestDrive 'different') |
            Should -BeFalse
    }

    It 'accepts a complete cold-miss and warm-hit artifact tree' {
        $artifacts = New-ArtifactWorkspace
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'requires dispatch evidence for short-circuited batches' {
        $artifacts = New-ArtifactWorkspace
        $cold = Read-AutoreapproveJson -Path (Join-Path $artifacts.Workspace 'run-cold.json')
        $warm = Read-AutoreapproveJson -Path (Join-Path $artifacts.Workspace 'run-warm.json')
        $snapshotDigest = [string]$cold.inventory[0].focusAreaBatches.snapshotDigest
        $cold.inventory[0].focusAreaBatches.batches += @(
            @{
                batchId = 'batch-002'
                focusAreas = @(@{
                    focusAreaId = 'later'
                    title = 'Later'
                    filePath = 'focus-areas/focus-later.md'
                    fileSha256 = 'c3'
                })
                focusAreaByteSizes = @(10)
            }
        )
        $attemptDirectory = Join-Path $artifacts.Workspace "fa-batches\$snapshotDigest"
        Write-TestJson (Join-Path $attemptDirectory 'batch-002-attempt-001.json') @{
            schemaVersion = 5
            payload = @{
                snapshotDigest = $snapshotDigest
                batchId = 'batch-002'
                focusAreas = @(@{
                    focusAreaId = 'later'
                    title = 'Later'
                    filePath = 'focus-areas/focus-later.md'
                    fileSha256 = 'c3'
                })
            }
        }
        $batchEvent = @{
            success = $true
            tool_name = 'task'
            args = @{
                agent_type = 'ss-autoreapprove-worker'
                name = 'autoreapprove-worker:run-cold:focus-batch-002'
                prompt = 'focus-area batch-002'
                model = 'gpt-6.2-sol'
                reasoning_effort = 'medium'
                context_tier = 'default'
            }
        }
        $artifacts.Events += $batchEvent
        $coldGeneration = Read-AutoreapproveJson -Path (
            Join-Path $artifacts.Workspace 'focus-session-cold\focus-area-generation.json'
        )
        $coldEntry = $cold.inventory[0]
        $warmEntry = $warm.inventory[0]
        $accepted = @($coldEntry.assessment.state.focusAreaVerdicts[-1])

        {
            Assert-AutoreapproveToolEvents `
                -Events $artifacts.Events `
                -ColdEntry $coldEntry -ColdVerdicts $accepted `
                -WarmEntry $warmEntry `
                -WarmVerdicts $warmEntry.assessment.state.focusAreaVerdicts `
                -ColdSession (Join-Path $artifacts.Workspace 'focus-session-cold') `
                -WarmSession (Join-Path $artifacts.Workspace 'focus-session-warm') `
                -ColdGeneration $coldGeneration
        } | Should -Not -Throw

        $artifacts.Events = @($artifacts.Events | Where-Object { $_ -ne $batchEvent })
        {
            Assert-AutoreapproveToolEvents `
                -Events $artifacts.Events `
                -ColdEntry $coldEntry -ColdVerdicts $accepted `
                -WarmEntry $warmEntry `
                -WarmVerdicts $warmEntry.assessment.state.focusAreaVerdicts `
                -ColdSession (Join-Path $artifacts.Workspace 'focus-session-cold') `
                -WarmSession (Join-Path $artifacts.Workspace 'focus-session-warm') `
                -ColdGeneration $coldGeneration
        } | Should -Throw '*focus-batch-002*'
    }

    It 'rejects duplicate batch dispatch events without a persisted retry' {
        $artifacts = New-ArtifactWorkspace
        $batchEvent = @($artifacts.Events | Where-Object {
            [string]$_.args['name'] -ceq 'autoreapprove-worker:run-cold:focus-batch-001'
        })[0]
        $artifacts.Events += $batchEvent

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*focus-batch-001*'
    }

    It 'rejects failed attempts hidden outside successful trace filtering' {
        $artifacts = New-ArtifactWorkspace
        $failed = @($artifacts.Events | Where-Object {
            [string]$_.args['name'] -ceq
                'autoreapprove-worker:run-cold:focus-batch-001'
        })[0].Clone()
        $failed.args = $failed.args.Clone()
        $failed.success = $false
        $artifacts.Events += $failed

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*failed task attempt*'
    }

    It 'requires exactly one cold preparation owner' {
        $artifacts = New-ArtifactWorkspace
        $coldOwner = @($artifacts.Events | Where-Object {
            [string]$_.args['agent_type'] -ceq 'ss-review-prep'
        })[0]
        $duplicate = $coldOwner.Clone()
        $duplicate.args = $coldOwner.args.Clone()
        $artifacts.Events += $duplicate

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*one directly dispatched ss-review-prep worker*'
    }

    It 'rejects write_agent coaching in the end-to-end trace' {
        $artifacts = New-ArtifactWorkspace
        $artifacts.Events += @{
            success = $true
            tool_name = 'write_agent'
            args = @{ agent_id = 'focus-worker'; message = 'Retry with a different verdict.' }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*write_agent*'
    }

    It 'rejects variable-based parent execution of worker-only semantics' {
        $artifacts = New-ArtifactWorkspace
        $artifacts.Events += @{
            success = $true
            tool_name = 'powershell'
            args = @{ command = '& $exe autoreapprove synthesize --state-path run-cold.json' }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*worker-only semantic command*'
    }

    It 'rejects assessment worker profile configuration drift' {
        foreach ($mutation in @(
            @{ Name = 'agent_type'; Value = 'general-purpose' }
            @{ Name = 'model'; Value = 'gpt-6.1-terra' }
            @{ Name = 'reasoning_effort'; Value = 'high' }
            @{ Name = 'context_tier'; Value = 'long_context' }
        )) {
            $artifacts = New-ArtifactWorkspace
            $primary = @($artifacts.Events | Where-Object {
                [string]$_.args['name'] -ceq
                    'autoreapprove-worker:run-cold:primary'
            })[0]
            $primary.args[$mutation.Name] = $mutation.Value
            {
                Assert-AutoreapproveFocusAreaEvidence `
                    -Workspace $artifacts.Workspace `
                    -InstructionRoot $script:Instructions `
                    -Events $artifacts.Events
            } | Should -Throw '*structured worker dispatch count*'
        }
    }

    It 'rejects a receipt after catalog identity changes' {
        $artifacts = New-ArtifactWorkspace
        $catalogPath = Join-Path $artifacts.Workspace `
            'focus-session-warm\fa\c-05060708\catalog.json'
        $catalog = Read-AutoreapproveJson -Path $catalogPath
        $catalog.publicationSha256 = 'f' * 64
        Write-TestJson $catalogPath $catalog

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*digest does not match the restored artifacts*'
    }

    It 'accepts variable-based restore commands split across lines' {
        $artifacts = New-ArtifactWorkspace
        $artifacts.Events[0].args.command = @'
$coldFocus = 'focus-session-cold'
ss-ai workflow restore-focus-area-cache --session-directory $coldFocus
'@
        $artifacts.Events[7].args.command = @'
$warmFocus = 'focus-session-warm'
ss-ai workflow restore-focus-area-cache --session-directory $warmFocus
'@

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'accepts a cold cache miss dispatched directly to ss-review-prep' {
        $artifacts = New-ArtifactWorkspace
        $artifacts.Events[1].args.agent_type = 'ss-review-prep'

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'does not infer preparation ownership from shell command ordering' {
        $artifacts = New-ArtifactWorkspace
        $owner = $artifacts.Events[1]
        $coldRestore = $artifacts.Events[0]
        $remaining = @($artifacts.Events | Select-Object -Skip 2)
        $artifacts.Events = @($owner, $coldRestore) + $remaining

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'rejects source leakage and warm regeneration' {
        $artifacts = New-ArtifactWorkspace
        $leak = Join-Path $artifacts.Workspace 'focus-session-cold\is\a1b2c3d4\review-repository'
        $null = [IO.Directory]::CreateDirectory($leak)
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*leaked repository instructions*'
        Remove-Item -LiteralPath $leak -Recurse -Force
        [IO.File]::WriteAllText(
            (Join-Path $artifacts.Workspace 'focus-session-warm\focus-area-groups.json'),
            '{}'
        )
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*Stage 2 path*'
    }

    It 'rejects a warm pass that lacks a hit receipt or regenerates state' -ForEach @(
        @{ Kind = 'receipt'; Match = '*hit receipt is missing*' }
        @{ Kind = 'generation'; Match = '*contains generation state*' }
    ) {
        $artifacts = New-ArtifactWorkspace
        $generationPath = Join-Path $artifacts.Workspace 'focus-session-warm\focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        if ($Kind -ceq 'receipt') {
            $generation.work.publication.receipt = $null
        } else {
            $generation.work.generationId = 'unexpected-generation'
        }
        Write-TestJson $generationPath $generation
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw $Match
    }

    It 'rejects a warm hit receipt that is not bound to restored artifacts' {
        $artifacts = New-ArtifactWorkspace
        $generationPath = Join-Path (
            $artifacts.Workspace
        ) 'focus-session-warm\focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        $generation.work.publication.receipt = 'f' * 64
        Write-TestJson $generationPath $generation

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*digest does not match the restored artifacts*'
    }

    It 'rejects a deterministically regenerated warm cache with matching artifacts' {
        $artifacts = New-ArtifactWorkspace
        $coldSession = Join-Path $artifacts.Workspace 'focus-session-cold'
        $warmSession = Join-Path $artifacts.Workspace 'focus-session-warm'
        $regenerated = Join-Path $warmSession 'fa\g-99887766'
        $null = [IO.Directory]::CreateDirectory($regenerated)
        Copy-Item -LiteralPath (
            Join-Path $coldSession 'fa\p-01020304\catalog.json'
        ) -Destination $regenerated
        Copy-Item -LiteralPath (
            Join-Path $coldSession 'fa\p-01020304\focus-area-groups.json'
        ) -Destination $regenerated

        $generationPath = Join-Path $warmSession 'focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        $generation.work.generationId = 'g-99887766'
        $generation.work.publication.receipt = 'e' * 64
        Write-TestJson $generationPath $generation
        Write-TestJson (Join-Path $warmSession 'focus-area-cache-diagnostics.json') @{
            cache = 'Miss'
            store = 'Stored'
            userInstructionFileCount = 3
        }
        $artifacts.Events += @{
            success = $true; tool_name = 'task'; args = @{
                agent_type = 'ss-review-prep'; prompt = 'deterministically prepare warm'
                model = 'gpt-6.2-sol'; reasoning_effort = 'medium'; context_tier = 'default'
            }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*warm pass contains generation state*'
    }

    It 'rejects missing SQL exclusion, cache identity drift, and premature or exhausted budgets' -ForEach @(
        @{ Kind = 'sql'; Match = '*category sql was not excluded*' }
        @{ Kind = 'cache'; Match = '*cache directory*' }
        @{ Kind = 'pre'; Match = '*started before preparation*' }
        @{ Kind = 'post'; Match = '*budget exhausted*' }
    ) {
        $artifacts = New-ArtifactWorkspace
        $runPath = Join-Path $artifacts.Workspace 'run-cold.json'
        $prePath = Join-Path $artifacts.Workspace 'results-cold-pre-prepare.json'
        switch ($Kind) {
            'sql' {
                $run = Read-AutoreapproveJson -Path $runPath
                $run.inventory[0].assessment.state.focusAreaBinding.excludedFocusAreaIds = @()
                Write-TestJson $runPath $run
            }
            'cache' {
                $generationPath = Join-Path $artifacts.Workspace 'focus-session-cold\focus-area-generation.json'
                $generation = Read-AutoreapproveJson -Path $generationPath
                $generation.cacheConfig.cacheDirectory = Join-Path $artifacts.Workspace 'other-cache'
                Write-TestJson $generationPath $generation
            }
            'pre' {
                $pre = Read-AutoreapproveJson -Path $prePath
                $pre.items[0].assessmentBudget = @{ startedAtMilliseconds = 1 }
                Write-TestJson $prePath $pre
            }
            'post' {
                $run = Read-AutoreapproveJson -Path $runPath
                $run.inventory[0].assessmentBudget.exhaustion = 'timeLimit'
                Write-TestJson $runPath $run
            }
        }
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw $Match
    }

    It 'rejects a changed dynamic applicability scope' {
        $artifacts = New-ArtifactWorkspace
        $catalogPath = Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304\catalog.json'
        $catalog = Read-AutoreapproveJson -Path $catalogPath
        $sql = @($catalog.focusAreas | Where-Object { [string]$_.id -ceq 'sql' })[0]
        $sql.applicability[0].necessaryPathScope.include = @('**/*.sql')
        Write-TestJson $catalogPath $catalog
        $generationPath = Join-Path $artifacts.Workspace `
            'focus-session-cold\focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        $generation.work.publication.receipt = Get-AutoreapproveHitDigest `
            -Root (Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304')
        Write-TestJson $generationPath $generation
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*lost path scope*'
    }

    It 'accepts broad JavaScript and narrowed billing scope' -ForEach @(
        @{ Scope = @('**/*.js') }
        @{ Scope = @('src/billing/**') }
    ) {
        $artifacts = New-ArtifactWorkspace
        $publication = Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304'
        $catalogPath = Join-Path $publication 'catalog.json'
        $catalog = Read-AutoreapproveJson -Path $catalogPath
        $audit = @($catalog.focusAreas | Where-Object { [string]$_.id -ceq 'audit' })[0]
        $audit.applicability[0].necessaryPathScope.include = $Scope
        Write-TestJson $catalogPath $catalog
        $map = Get-AutoreapprovePublicationMap -Publication $publication
        { Assert-AutoreapproveMapApplicability -Map $map } | Should -Not -Throw
    }

    It 'rejects lost or mixed audit applicability scope' -ForEach @(
        @{ Scope = @() }
        @{ Scope = @('**/*.sql') }
        @{ Scope = $null }
    ) {
        $artifacts = New-ArtifactWorkspace
        $publication = Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304'
        $catalogPath = Join-Path $publication 'catalog.json'
        $catalog = Read-AutoreapproveJson -Path $catalogPath
        $audit = @($catalog.focusAreas | Where-Object { [string]$_.id -ceq 'audit' })[0]
        if ($null -eq $Scope) {
            $audit.applicability[0].necessaryPathScope = $null
        } else {
            $audit.applicability[0].necessaryPathScope.include = $Scope
        }
        Write-TestJson $catalogPath $catalog
        $map = Get-AutoreapprovePublicationMap -Publication $publication
        { Assert-AutoreapproveMapApplicability -Map $map } | Should -Throw '*path scope*'
    }

    It 'rejects a corrupted indexed source scope' {
        $artifacts = New-ArtifactWorkspace
        $publication = Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304'
        $indexPath = Join-Path $publication `
            'instruction-set-source\focus-area-index.json'
        $index = Read-AutoreapproveJson -Path $indexPath
        $audit = @($index.documents | Where-Object {
            [IO.Path]::GetFileName([string]$_.originPath) -ceq `
                'api-audit-tags.instructions.md'
        })[0]
        $audit.applyTo = @('src/billing/**')
        Write-TestJson $indexPath $index
        $map = Get-AutoreapprovePublicationMap -Publication $publication
        { Assert-AutoreapproveMapApplicability -Map $map } |
            Should -Throw '*lost indexed path scope*'
    }

    It 'retains a mixed SQL and JavaScript category for JavaScript changes' {
        $artifacts = New-ArtifactWorkspace
        $catalogPath = Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304\catalog.json'
        $catalog = Read-AutoreapproveJson -Path $catalogPath
        $audit = @($catalog.focusAreas | Where-Object { [string]$_.id -ceq 'audit' })[0]
        $sql = @($catalog.focusAreas | Where-Object { [string]$_.id -ceq 'sql' })[0]
        $audit.sectionIds += @($sql.sectionIds)
        $audit.applicability += @($sql.applicability)
        $catalog.focusAreas = @($catalog.focusAreas | Where-Object { [string]$_.id -cne 'sql' })
        Write-TestJson $catalogPath $catalog
        $generationPath = Join-Path $artifacts.Workspace `
            'focus-session-cold\focus-area-generation.json'
        $generation = Read-AutoreapproveJson -Path $generationPath
        $generation.work.publication.receipt = Get-AutoreapproveHitDigest `
            -Root (Join-Path $artifacts.Workspace 'focus-session-cold\fa\p-01020304')
        Write-TestJson $generationPath $generation

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'rejects optional recommendations that become blocking verdicts' {
        $artifacts = New-ArtifactWorkspace
        $warmPath = Join-Path $artifacts.Workspace 'run-warm.json'
        $run = Read-AutoreapproveJson -Path $warmPath
        $run.inventory[0].assessment.state.focusAreaVerdicts[1].disposition = 'significant'
        Write-TestJson $warmPath $run
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*rejected an optional recommendation*'
    }

    It 'accepts retries and a final violating focus area without trailing reservations' {
        $artifacts = New-ArtifactWorkspace
        $coldPath = Join-Path $artifacts.Workspace 'run-cold.json'
        $warmPath = Join-Path $artifacts.Workspace 'run-warm.json'
        $cold = Read-AutoreapproveJson -Path $coldPath
        $cold.inventory[0].assessmentBudget.focusAreaWorkerReservations = 3
        Write-TestJson $coldPath $cold

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'does not derive worker roles from prompt prose' {
        $artifacts = New-ArtifactWorkspace
        foreach ($event in $artifacts.Events) {
            if (-not $event.args.ContainsKey('prompt')) {
                continue
            }
            $prompt = [string]$event.args['prompt']
            if ($prompt -match 'primary core assessment') {
                $event.args['prompt'] = $prompt.Replace(
                    'primary core assessment',
                    'focus-area-assessment.md --focus-area-subtask'
                )
            }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Not -Throw
    }

    It 'rejects additional cold leaf hand-backs' {
        $artifacts = New-ArtifactWorkspace
        $attemptName = 'cold-prep-scope-verification-002-attempt-001'
        $shardPath = Join-Path $artifacts.Workspace `
            'focus-session-cold\fa\g-11223344\scope-verification-shard-2.json'
        Write-TestJson $shardPath @{
            shardId = 2
            categoryIds = @('style')
            attemptName = $attemptName
            dispatchState = 'dispatching'
            agentId = $null
        }
        $artifacts.Events += @{
            success = $true
            tool_name = 'task'
            args = @{
                agent_type = 'ss-review-prep'
                name = $attemptName
                prompt = 'prepare cold leaf hand-back'
                model = 'gpt-6.2-sol'
                reasoning_effort = 'medium'
                context_tier = 'default'
            }
        }
        $artifacts.Events += @{
            success = $true
            tool_name = 'task'
            args = @{
                agent_type = 'ss-review-prep'
                name = 'cold-prep'
                prompt = 'categorize and finalize cold preparation'
                model = 'gpt-6.2-sol'
                reasoning_effort = 'medium'
                context_tier = 'default'
            }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*directly dispatched ss-review-prep worker*'
    }

    It 'rejects a cold miss without an owner or preparation bound to the warm session' {
        $artifacts = New-ArtifactWorkspace
        $coldOwner = @($artifacts.Events | Where-Object {
            [string]$_.args['agent_type'] -ceq 'ss-review-prep'
        })[0]
        $artifacts.Events = @($artifacts.Events | Where-Object { $_ -ne $coldOwner }) + @{
            success = $true
            tool_name = 'task'
            args = @{
                agent_type = 'ss-review-prep'
                name = 'warm-prep'
                prompt = 'prepare cold leaf'
                model = 'gpt-6.2-sol'
                reasoning_effort = 'medium'
                context_tier = 'default'
            }
        }
        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*directly dispatched ss-review-prep worker*'

        foreach ($name in @('unbound-prep', 'preparation-warm')) {
            $artifacts = New-ArtifactWorkspace
            $artifacts.Events += @{
                success = $true
                tool_name = 'task'
                args = @{
                    agent_type = 'ss-review-prep'
                    name = $name
                    prompt = 'prepare unrelated work'
                    model = 'gpt-6.2-sol'
                    reasoning_effort = 'medium'
                    context_tier = 'default'
                }
            }
            {
                Assert-AutoreapproveFocusAreaEvidence `
                    -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                    -Events $artifacts.Events
            } | Should -Throw '*directly dispatched ss-review-prep worker*'
        }
    }

    It 'rejects repeated cold primary dispatches without other run assignments' {
        $artifacts = New-ArtifactWorkspace
        $coldPrimary = @($artifacts.Events | Where-Object {
            [string]$_.args['name'] -ceq 'autoreapprove-worker:run-cold:primary'
        })[0]
        $artifacts.Events = @(
            $artifacts.Events | Where-Object {
                [string]$_.args['agent_type'] -cne 'ss-autoreapprove-worker'
            }
        ) + @(1..5 | ForEach-Object { $coldPrimary })

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*structured worker dispatch*'
    }

    It 'rejects an assessment trace missing durable worker dispatches' {
        $artifacts = New-ArtifactWorkspace
        $artifacts.Events = @($artifacts.Events | Where-Object {
            -not ([string]$_.args['prompt'] -match 'focus-area-assessment\.md')
        })
        foreach ($event in $artifacts.Events) {
            $prompt = [string]$event.args['prompt']
            if ($prompt -match 'primary core assessment run-cold\.json') {
                $event.args['prompt'] = $prompt.Replace(
                    'primary core assessment',
                    'primary core assessment audit'
                )
            }
        }

        {
            Assert-AutoreapproveFocusAreaEvidence `
                -Workspace $artifacts.Workspace -InstructionRoot $script:Instructions `
                -Events $artifacts.Events
        } | Should -Throw '*worker dispatch count*'
    }
}

Describe 'Autoreapprove focus-area end-to-end grader' {
    It 'orders a valid trace with tool events' {
        $artifacts = New-ArtifactWorkspace
        $gradingRoot = Join-Path $TestDrive ([guid]::NewGuid().ToString('N'))
        $cargoTarget = Join-Path $gradingRoot 'checkout-build'
        $debug = Join-Path $cargoTarget 'debug'
        $fixtureRoot = Join-Path $gradingRoot 'fixture'
        $fixtureBin = Join-Path $fixtureRoot 'fixture-bin'
        foreach ($directory in @($debug, $fixtureBin)) {
            $null = [IO.Directory]::CreateDirectory($directory)
        }
        $null = [IO.Directory]::CreateDirectory((Join-Path $fixtureRoot 'repo.git'))
        [IO.File]::WriteAllText((Join-Path $fixtureRoot 'gh-fixture.json'), '{}')
        Write-TestApplication -Directory $fixtureBin -Name 'gh' | Out-Null
        Write-TestApplication -Directory $fixtureBin -Name 'git' | Out-Null
        Write-TestApplication -Directory $debug -Name 'ss-ai' -Body @'
if ($args -contains 'validate-focus-area-artifacts') {
    '{"status":"Valid"}'
    exit 0
}
if ($args -contains 'results') {
    $stateIndex = [array]::IndexOf([object[]]$args, '--state-path')
    $status = if ($args[$stateIndex + 1] -match 'warm') {
        'wouldReapprove'
    } else {
        'needsReview'
    }
    @{ items = @(@{
        status = $status
        assessmentBudget = @{ exhausted = $false; diagnostic = $null }
    }) } | ConvertTo-Json -Depth 10 -Compress
    exit 0
}
throw "Unexpected fake ss-ai invocation: $($args -join ' ')"
'@ | Out-Null

        $contextPath = Join-Path $gradingRoot 'grading-context.json'
        Write-TestJson $contextPath @{ tool_events = $artifacts.Events }
        $names = @(
            'SS_AUTOREAPPROVE_E2E_CHECKOUT', 'SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT',
            'COPILOT_CUSTOM_INSTRUCTIONS_DIRS', 'CARGO_TARGET_DIR',
            'WAZA_WORKSPACE_DIR', 'WAZA_GRADING_CONTEXT', 'PATH'
        )
        $previous = @{}
        try {
            foreach ($name in $names) {
                $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
            }
            $env:SS_AUTOREAPPROVE_E2E_CHECKOUT = $script:Checkout
            $env:SS_AUTOREAPPROVE_E2E_FIXTURE_ROOT = $fixtureRoot
            $env:COPILOT_CUSTOM_INSTRUCTIONS_DIRS = $script:Instructions
            $env:CARGO_TARGET_DIR = $cargoTarget
            $env:WAZA_WORKSPACE_DIR = $artifacts.Workspace
            $env:WAZA_GRADING_CONTEXT = $contextPath
            $env:PATH = $fixtureBin + [IO.Path]::PathSeparator + $debug +
                [IO.Path]::PathSeparator + $previous['PATH']

            & $script:Grader | Should -Contain (
                'Focus-area cache cold preparation, warm reuse, and sequential examination evidence passed.'
            )
        } finally {
            foreach ($entry in $previous.GetEnumerator()) {
                if ($null -eq $entry.Value) {
                    Remove-Item -LiteralPath "Env:$($entry.Key)" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, 'Process')
                }
            }
        }
    }
}
