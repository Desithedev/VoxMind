param(
    [switch]$SkipRelease
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

function Write-GateHeader([string]$Name) {
    Write-Host ""
    Write-Host "=== GATE: $Name ===" -ForegroundColor Cyan
}

function Fail-Gate([string]$Message) {
    Write-Host "FAILED: $Message" -ForegroundColor Red
    Pop-Location
    exit 1
}

try {
    # Gate 1: Backend file size limit (<= 500 lines for all Rust source files under crates/*/src and apps/desktop/src-tauri/src)
    Write-GateHeader "1. Backend File Size (<= 500 lines/file)"
    $beFiles = @()
    $beFiles += Get-ChildItem -Path (Join-Path $RepoRoot "crates") -Filter "*.rs" -Recurse |
        Where-Object { $_.FullName -match '\\src\\' }
    $beFiles += Get-ChildItem -Path (Join-Path $RepoRoot "apps\desktop\src-tauri\src") -Filter "*.rs" -Recurse

    $oversized = @()
    foreach ($f in $beFiles) {
        $count = (Get-Content -LiteralPath $f.FullName).Count
        if ($count -gt 500) {
            $rel = $f.FullName.Substring($RepoRoot.Length + 1)
            $oversized += "$rel ($count lines)"
        }
    }
    if ($oversized.Count -gt 0) {
        Fail-Gate ("Files exceeding 500 lines:`n  - " + ($oversized -join "`n  - "))
    }
    Write-Host "OK: All $($beFiles.Count) backend src Rust files are <= 500 lines." -ForegroundColor Green

    # Gate 2: Character hygiene (zero U+00B7 across all git-tracked files)
    Write-GateHeader "2. Hygiene (Zero U+00B7 middle dots)"
    $tracked = git ls-files
    if ($LASTEXITCODE -ne 0) { Fail-Gate "git ls-files failed" }
    $middleDot = [char]0x00B7
    $badChars = @()
    foreach ($rel in $tracked) {
        $full = Join-Path $RepoRoot $rel
        if (Test-Path -LiteralPath $full -PathType Leaf) {
            $content = Get-Content -LiteralPath $full -Raw -Encoding UTF8 -ErrorAction SilentlyContinue
            if ($null -ne $content -and $content.IndexOf($middleDot) -ge 0) {
                $badChars += $rel
            }
        }
    }
    if ($badChars.Count -gt 0) {
        Fail-Gate ("Found U+00B7 middle dot in: " + ($badChars -join ", "))
    }
    Write-Host "OK: Zero U+00B7 characters across $($tracked.Count) tracked files." -ForegroundColor Green

    # Gate 3: Non-test Rust static safety scan (no panic!/todo!/unimplemented!/unsafe/unwrap/expect outside tests)
    Write-GateHeader "3. Static Safety Scan (Non-test Rust)"
    $nonTestFiles = $beFiles | Where-Object {
        $_.Name -ne "tests.rs" -and $_.Name -notlike "*_tests.rs" -and $_.FullName -notmatch '\\src\\bin\\'
    }
    $forbidden = @()
    $pattern = '\b(todo!|unimplemented!|panic!)\s*\(|\bunsafe\s*\{|\.\s*unwrap\s*\(\)|\.\s*expect\s*\('
    foreach ($f in $nonTestFiles) {
        $lines = Get-Content -LiteralPath $f.FullName
        for ($i = 0; $i -lt $lines.Count; $i++) {
            $line = $lines[$i]
            if ($line -match '^\s*#\[cfg\(test\)\]') { break }
            $trimmed = $line.Trim()
            if ($trimmed.StartsWith("//")) { continue }
            if ($trimmed -match $pattern) {
                $rel = $f.FullName.Substring($RepoRoot.Length + 1)
                $forbidden += "${rel}:$($i + 1): $trimmed"
            }
        }
    }
    if ($forbidden.Count -gt 0) {
        Fail-Gate ("Forbidden constructs in non-test Rust:`n  - " + ($forbidden -join "`n  - "))
    }
    Write-Host "OK: Zero forbidden panic/unsafe/unwrap/expect constructs in $($nonTestFiles.Count) non-test files." -ForegroundColor Green

    # Gate 4: Format check
    Write-GateHeader "4. Rust Format (cargo fmt --check)"
    cargo fmt --check
    if ($LASTEXITCODE -ne 0) { Fail-Gate "cargo fmt --check failed" }

    # Gate 5: Clippy strict lint
    Write-GateHeader "5. Rust Clippy (-D warnings)"
    cargo clippy --workspace --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { Fail-Gate "cargo clippy failed" }

    # Gate 6: Rustdoc strict check
    Write-GateHeader "6. Rustdoc (-D warnings)"
    $env:RUSTDOCFLAGS = "-D warnings"
    cargo doc --workspace --no-deps
    $docExit = $LASTEXITCODE
    Remove-Item Env:RUSTDOCFLAGS -ErrorAction SilentlyContinue
    if ($docExit -ne 0) { Fail-Gate "cargo doc failed" }

    # Gate 7: Workspace Rust tests (debug)
    Write-GateHeader "7. Rust Tests (Debug)"
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { Fail-Gate "cargo test --workspace failed" }

    # Gate 8: Frontend TypeScript, Vitest, and Vite Build (runs before release Rust check so `apps/desktop/dist` is fresh)
    Write-GateHeader "8. Frontend Typecheck, Vitest & Build"
    pnpm --dir apps/desktop exec tsc --noEmit
    if ($LASTEXITCODE -ne 0) { Fail-Gate "tsc --noEmit failed" }
    pnpm --dir apps/desktop test
    if ($LASTEXITCODE -ne 0) { Fail-Gate "vitest failed" }
    pnpm --dir apps/desktop build
    if ($LASTEXITCODE -ne 0) { Fail-Gate "vite build failed" }

    # Gate 9: Workspace Rust tests (release with desktop `custom-protocol` so `target/release/call-agent-desktop.exe`
    # stays a production embedded-frontend binary instead of falling back to `localhost:1420`)
    if (-not $SkipRelease) {
        Write-GateHeader "9. Rust Tests (Release + Embedded Frontend)"
        cargo test --workspace --release --features call-agent-desktop/custom-protocol
        if ($LASTEXITCODE -ne 0) { Fail-Gate "cargo test --workspace --release failed" }

        $releaseExe = Join-Path $RepoRoot "target\release\call-agent-desktop.exe"
        if (Test-Path -LiteralPath $releaseExe) {
            $exeText = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($releaseExe))
            if (-not $exeText.Contains("/assets/index-")) {
                Fail-Gate "target/release/call-agent-desktop.exe is missing embedded frontend assets (/assets/index-); custom-protocol was not active"
            }
        }
    } else {
        Write-Host "SKIPPED: Gate 9 (Release tests) via -SkipRelease" -ForegroundColor Yellow
    }

    # Gate 10: License compliance (zero GPL/AGPL/LGPL runtime deps)
    Write-GateHeader "10. License Compliance (Zero Copyleft Runtime Deps)"
    $treeOut = cargo tree -e normal --workspace --format "{p} ({l})"
    if ($LASTEXITCODE -ne 0) { Fail-Gate "cargo tree failed" }
    $copyleft = $treeOut | Where-Object { $_ -match '\b(A?GPL|LGPL)\b' }
    if ($copyleft.Count -gt 0) {
        Fail-Gate ("Copyleft runtime dependencies detected:`n  - " + ($copyleft -join "`n  - "))
    }
    Write-Host "OK: Zero copyleft runtime dependencies." -ForegroundColor Green

    Write-Host ""
    Write-Host "ALL QUALITY GATES PASSED!" -ForegroundColor Green
}
finally {
    Pop-Location
}
