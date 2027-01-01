<#
.SYNOPSIS
  NAV-01 search core benchmark script (FP-1 / AC-5, exploratory).
.DESCRIPTION
  Runs the deterministic Rust core harness of the search engine
  (crates/core/examples/nav01_search.rs), computes nearest-rank p50/p95/p99
  over the query samples and writes the report to perf/exploratory/
  nav01-search.json (the file name is fixed by the requirement; a re-run
  overwrites the same file).

  The reference machine is not locked, so the data of this machine is
  exploratory data: the report always carries gate_enforced=false (AC-5 has
  no blocking gate) and a reference_machine_note that states that the data
  does not constitute a gate conclusion. The script exits with 2 on a
  machine that is not the locked reference machine; pass
  -AllowNonReferenceMachine to explicitly acknowledge the exploratory run
  and exit 0.
#>
param(
    [int]$Queries = 200,
    [int]$Runs = 1,
    [int]$WarmupRuns = 1,
    [switch]$AllowNonReferenceMachine,
    [string]$OutputDir = 'perf/exploratory'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
# AC-5: the p95 budget is an exploratory target (100 ms), never a gate.
$gateBudgetUs = 100000

function Get-NearestRank {
    param([double[]]$Sorted, [int]$Percent)
    if ($null -eq $Sorted -or $Sorted.Count -eq 0) { return 0 }
    $rank = [math]::Ceiling($Percent / 100.0 * $Sorted.Count)
    $index = [math]::Max(0, [int]$rank - 1)
    if ($index -ge $Sorted.Count) { $index = $Sorted.Count - 1 }
    return [int64][math]::Round($Sorted[$index])
}

function Get-MachineInfo {
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    $os = Get-CimInstance Win32_OperatingSystem
    $disk = Get-CimInstance Win32_DiskDrive | Where-Object { $_.MediaType -match 'SSD|solid' } | Select-Object -First 1
    $defender = $null
    try {
        $defender = (Get-MpComputerStatus -ErrorAction Stop).RealTimeProtectionEnabled
    } catch { $defender = $null }
    $logicalCores = if ($cpu) { [int]$cpu.NumberOfLogicalProcessors } else { 0 }
    $physicalCores = if ($cpu) { [int]$cpu.NumberOfCores } else { 0 }
    $totalRamGb = if ($os) { [math]::Round([double]$os.TotalVisibleMemorySize / 1MB, 1) } else { 0 }
    $win11 = $os -and $os.Caption -match 'Windows 11'
    $isReference = $win11 -and $physicalCores -eq 8 -and $logicalCores -eq 16 -and
        $totalRamGb -ge 30 -and $totalRamGb -le 34 -and $null -ne $disk -and
        $defender -eq $false
    $machineId = if ($env:COMPUTERNAME) { $env:COMPUTERNAME.ToLowerInvariant() } else { 'unknown-host' }
    return [ordered]@{
        machine_id = $machineId
        os = if ($os) { $os.Caption } else { 'unknown' }
        cpu = if ($cpu) { $cpu.Name } else { 'unknown' }
        physical_cores = $physicalCores
        logical_cores = $logicalCores
        total_ram_gb = $totalRamGb
        nvme_detected = ($null -ne $disk)
        defender_realtime_enabled = $defender
        display = '1080p 60Hz (manual confirmation required)'
        reference_machine_locked = $isReference
    }
}

$machine = Get-MachineInfo
$useExploratory = (-not $machine.reference_machine_locked) -or $AllowNonReferenceMachine
if (-not $machine.reference_machine_locked -and -not $AllowNonReferenceMachine) {
    Write-Warning "Not a locked reference machine; writing to perf/exploratory/ and exiting 2. Pass -AllowNonReferenceMachine to explicitly acknowledge the exploratory run and exit 0 (the output path and gate_enforced=false are unchanged either way)."
    $useExploratory = $true
}

$harnessArgs = @(
    'run', '--release', '--example', 'nav01_search', '--',
    '--queries', [string]$Queries,
    '--json'
)

Push-Location $repoRoot
$previousEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
try {
    $lines = & cargo @harnessArgs 2>&1
    $cargoExit = $LASTEXITCODE
} finally {
    $ErrorActionPreference = $previousEap
    Pop-Location
}
if ($cargoExit -ne 0) {
    Write-Error ("nav01_search harness failed with exit code {0}: {1}" -f $cargoExit, ($lines -join [Environment]::NewLine))
    exit $cargoExit
}

$samples = @()
$summary = $null
foreach ($line in $lines) {
    $text = [string]$line
    if (-not $text.TrimStart().StartsWith('{')) { continue }
    try { $record = $text | ConvertFrom-Json } catch { Write-Warning "Skipping non-JSON line: $text"; continue }
    switch ($record.kind) {
        'sample' { $samples += $record }
        'summary' { $summary = $record }
        default { }
    }
}
if ($samples.Count -eq 0) { throw 'harness emitted no query samples' }
if ($null -eq $summary) { throw 'harness emitted no snapshot summary' }

$durations = @($samples | ForEach-Object { [double]$_.duration_us } | Sort-Object)
$over = @($samples | Where-Object { [double]$_.duration_us -gt $gateBudgetUs }).Count
$stats = [ordered]@{
    count = $samples.Count
    p50_us = Get-NearestRank -Sorted $durations -Percent 50
    p95_us = Get-NearestRank -Sorted $durations -Percent 95
    p99_us = Get-NearestRank -Sorted $durations -Percent 99
    max_us = [int64][math]::Round($durations[$durations.Count - 1])
    over_budget_count = $over
}

# AC-5 is exploratory: the gate is recorded, never enforced (gate_enforced
# stays false regardless of the numbers). gate_pass is derived from the
# statistics (samples over the budget) so the field tracks the measured run
# instead of being hard-coded.
$gatePass = ($over -eq 0)
$gateEnforced = $false

if ($useExploratory) {
    $targetDir = Join-Path $repoRoot 'perf/exploratory'
} elseif ($OutputDir -eq 'perf/exploratory') {
    $targetDir = Join-Path (Join-Path $repoRoot 'perf/baseline') $machine.machine_id
} else {
    $targetDir = Join-Path $repoRoot $OutputDir
}
New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
# The file name is fixed by the requirement (perf/exploratory/nav01-search.json);
# a re-run overwrites the same file (explicit deviation from the sibling
# scripts' date-prefix convention, declared in design.md).
$reportPath = Join-Path $targetDir 'nav01-search.json'

$report = [ordered]@{
    generated_at = (Get-Date).ToString('o')
    machine = $machine
    cargo_profile = 'release'
    fixture = [ordered]@{
        path = $summary.workspace
        files = $summary.files
        symbols = $summary.symbols
        truncated_files = $summary.truncated_files
        synthetic = $true
        note = 'deterministic synthetic corpus: 10000 indexed files (2500 .cs with 4 symbols each, .md and extension-less mix) plus files inside ignored directories that the enumeration filters out'
    }
    runs = $Runs
    warmup_runs = $WarmupRuns
    sample_count = $samples.Count
    query_limit = 50
    gate_budget_us = $gateBudgetUs
    gate_pass = $gatePass
    gate_enforced = $gateEnforced
    stats = $stats
    reference_machine_note = 'The reference machine is not locked; this data is exploratory and does not constitute a gate conclusion. AC-5 sets no blocking gate (gate_enforced=false).'
}
$report | ConvertTo-Json -Depth 8 | Set-Content -Path $reportPath -Encoding utf8
Write-Output ("NAV-01 search report: {0}" -f $reportPath)
Write-Output ("query p50={0}us p95={1}us p99={2}us gate_enforced={3}" -f $stats.p50_us, $stats.p95_us, $stats.p99_us, $gateEnforced)
if ($useExploratory -and -not $AllowNonReferenceMachine) { exit 2 }
exit 0
