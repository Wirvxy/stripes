# Compare committed HEAD with build 3. Requires cached Cargo dependencies and Python 3.
# The archives, generated sources, targets and raw CSVs stay in a fresh build folder.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$run = New-Item -ItemType Directory -Path (Join-Path $root "build/rates-$([guid]::NewGuid().ToString('N'))")
Write-Host "Results in $run"

foreach ($side in 'after', 'before') {
    $revision = if ($side -eq 'before') { '2b497b7' } else { 'HEAD' }
    $commit = git -C $root rev-parse --verify "$revision^{commit}"
    if ($LASTEXITCODE) { throw "Cannot resolve $revision" }
    Write-Host "$side $commit"
    $archive = Join-Path $run.FullName "$side.zip"
    $src = Join-Path $run.FullName $side
    git -C $root archive --format=zip "--output=$archive" $commit -- Cargo.toml Cargo.lock crates assets
    if ($LASTEXITCODE) { throw "Cannot archive $commit" }
    Expand-Archive -LiteralPath $archive -DestinationPath $src
}

# Give the older controller exactly the same test as HEAD, changing only the extracted copy.
$bench = 'crates/proto/src/server/tests/rate_bench.rs'
[IO.File]::Copy("$run/after/$bench", "$run/before/$bench")
$server = "$run/before/crates/proto/src/server.rs"
$code = [IO.File]::ReadAllText($server)
if ($code -notmatch '(?m)^\s*mod rate_bench;') {
    $marker = 'mod tests {'
    if (-not $code.Contains($marker)) { throw 'Missing server test module' }
    [IO.File]::WriteAllText($server, $code.Replace($marker, "$marker`n    mod rate_bench;"))
}

foreach ($side in 'before', 'after') {
    $lines = cargo test --locked --offline --release -p proto --lib `
        --manifest-path "$run/$side/Cargo.toml" --target-dir "$run/$side/target" `
        rate_bench -- --ignored --nocapture
    if ($LASTEXITCODE) { throw "Simulation failed for $side" }
    # A single-threaded Rust test runner may prefix the first line with the test name.
    $rows = ($lines -replace '^test \S+ \.\.\. ', '') -match '^(case,kbps,|[\w-]+,\d+,)'
    if ($rows.Count -lt 2) { throw "No simulation data for $side" }
    $rows | Set-Content -LiteralPath "$run/$side.csv" -Encoding ascii
}
python "$PSScriptRoot/compare_pacing.py" --before "$run/before.csv" --after "$run/after.csv"
if ($LASTEXITCODE) { throw 'Comparison failed' }
