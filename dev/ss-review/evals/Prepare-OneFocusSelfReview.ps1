#Requires -Version 7.6

<#
.SYNOPSIS
Stages an isolated ss-review skill root with the evaluation's single criterion.

.DESCRIPTION
The source checkout remains unchanged. The staged directory contains the
ordinary workflow and native-command guidance, with only focus-areas.md
replaced by the reference-free criterion owned by this evaluation.
#>
[CmdletBinding(PositionalBinding = $false)]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
. (Join-Path $checkout 'evals\ss-review\fixtures\e2e\lib\SelfReviewEvidence.ps1')
if (-not $env:SS_REVIEW_E2E_CHECKOUT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout $env:SS_REVIEW_E2E_CHECKOUT) -or
    -not (Test-ReviewPathIdentity $checkout (Get-Location).ProviderPath)) {
    throw 'Set SS_REVIEW_E2E_CHECKOUT to this active checkout and run from the checkout root.'
}
if (-not $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT -or
    -not [IO.Path]::IsPathFullyQualified($env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT)) {
    throw 'Set SS_REVIEW_ONE_FOCUS_SKILL_ROOT to an absolute directory under the OS temp root.'
}

# Resolve raw spellings through symlinks before '..' so staged-root checks
# and staging operations target the same physical directory.
$destination = Resolve-ReviewCanonicalPath $env:SS_REVIEW_ONE_FOCUS_SKILL_ROOT
$temporaryRoot = Resolve-ReviewCanonicalPath ([IO.Path]::GetTempPath())
if (-not (Test-ReviewPathWithin -Path $destination -Root $temporaryRoot) -or
    (Test-ReviewPathIdentity $destination $temporaryRoot)) {
    throw 'The staged skill root must be a private directory under the OS temp root.'
}
if (Test-ReviewPathWithin -Path $destination -Root $checkout) {
    throw 'The staged skill root must not be inside the checkout.'
}
if (Test-Path -LiteralPath $destination) {
    throw "The staged skill root must be new for each evaluation run: $destination"
}

$source = Join-Path $checkout 'skills\ss-review'
$criterion = Join-Path $checkout 'evals\ss-review\fixtures\e2e\one-focus-criterion.md'
$parent = Split-Path -Parent $destination
$staging = Join-Path $parent ((Split-Path -Leaf $destination) + '.staging-' + [guid]::NewGuid().ToString('N'))
[void] [IO.Directory]::CreateDirectory($parent)
[void] [IO.Directory]::CreateDirectory($staging)
try {
    foreach ($entry in Get-ChildItem -Force -LiteralPath $source) {
        Copy-Item -LiteralPath $entry.FullName -Destination $staging -Recurse -Force
    }
    Copy-Item -LiteralPath $criterion -Destination (Join-Path $staging 'focus-areas.md') -Force
    [IO.Directory]::Move($staging, $destination)
} finally {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
}

Write-Output "Staged one-focus ss-review at $destination."
