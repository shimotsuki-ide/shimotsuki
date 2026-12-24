<#
.SYNOPSIS
  ED-01 10MB mixed-input latency benchmark and p95 gate (§5.2 / AC-1).
.DESCRIPTION
  Runs the deterministic Rust core harness, computes nearest-rank p50/p95/p99
  over non-cold-start samples, collects reference-machine facts and writes a
  JSON report to perf/baseline/<machine-id>/ (reference machine) or
  perf/exploratory/ (non-reference machine / first round: gate_enforced=false).
#>
param(
    [int]$Runs = 3,
    [int]$WarmupRuns = 1,
    [ValidateSet('ascii', 'ime', 'fullwidth', 'mixed')]
    [string]$InputMode = 'mixed',
    [int]$FileSizeBytes = 10485760,
    [switch]$AllowNonReferenceMachine,
    [switch]$MemoryProbe,
    [string]$OutputDir = 'perf/baseline'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$gateBudgetUs = 16700
$coldStartSamples = 120
$origins = @('Ascii', 'ImePreedit', 'ImeCommit', 'FullwidthPunctuation')

function Get-NearestRank {
    param([double[]]$Sorted, [int]$Percent)
    if ($null -eq $Sorted -or $Sorted.Count -eq 0) { return 0 }
    $rank = [math]::Ceiling($Percent / 100.0 * $Sorted.Count)
    $index = [math]::Max(0, [int]$rank - 1)
    if ($index -ge $Sorted.Count) { $index = $Sorted.Count - 1 }
    return [int64][math]::Round($Sorted[$index])
}

function Get-Stats {
    param([object[]]$Samples)
    if ($Samples.Count -eq 0) {
        return [ordered]@{
            count = 0; p50_us = 0; p95_us = 0; p99_us = 0; max_us = 0; over_budget_count = 0
        }
    }
    $durations = @($Samples | ForEach-Object { [double]$_.duration_us } | Sort-Object)
    $over = @($Samples | Where-Object { [double]$_.duration_us -gt $gateBudgetUs }).Count
    return [ordered]@{
        count = $Samples.Count
        p50_us = Get-NearestRank -Sorted $durations -Percent 50
        p95_us = Get-NearestRank -Sorted $durations -Percent 95
        p99_us = Get-NearestRank -Sorted $durations -Percent 99
        max_us = [int64][math]::Round($durations[$durations.Count - 1])
        over_budget_count = $over
    }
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
    Write-Warning "Not a locked §5.2 reference machine; writing to perf/exploratory/ and exiting 2. Pass -AllowNonReferenceMachine to record exploratory data."
    $useExploratory = $true
}

$fixture = Join-Path ([System.IO.Path]::GetTempPath()) ("shimotsuki-ed01-{0}.cs" -f $FileSizeBytes)
$harnessArgs = @(
    'run', '--release', '--example', 'ed01_latency', '--',
    '--fixture', $fixture,
    '--runs', [string]$Runs,
    '--warmup', [string]$WarmupRuns,
    '--input-mode', $InputMode,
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
    Write-Error ("ed01_latency harness failed with exit code {0}: {1}" -f $cargoExit, ($lines -join [Environment]::NewLine))
    exit $cargoExit
}

$samples = @()
foreach ($line in $lines) {
    $text = [string]$line
    if ($text.TrimStart().StartsWith('{')) {
        try { $samples += ($text | ConvertFrom-Json) } catch { Write-Warning "Skipping non-JSON line: $text" }
    }
}
if ($samples.Count -eq 0) { throw 'harness emitted no JSON samples' }

$nonCold = @($samples | Where-Object { -not $_.cold_start })
$statsByOrigin = [ordered]@{}
foreach ($origin in $origins) {
    $statsByOrigin[$origin] = Get-Stats -Samples @($nonCold | Where-Object { $_.origin -eq $origin })
}
$overall = Get-Stats -Samples $nonCold
$gatePass = ($overall.p95_us -le $gateBudgetUs) -and
    @($origins | Where-Object { $statsByOrigin[$_].p95_us -gt $gateBudgetUs }).Count -eq 0
$gateEnforced = (-not $useExploratory) -and $machine.reference_machine_locked

$dateTag = (Get-Date).ToString('yyyyMMdd')
if ($useExploratory) {
    $targetDir = Join-Path $repoRoot 'perf/exploratory'
} elseif ($OutputDir -eq 'perf/baseline') {
    $targetDir = Join-Path (Join-Path $repoRoot 'perf/baseline') $machine.machine_id
} else {
    $targetDir = Join-Path $repoRoot $OutputDir
}
New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
$reportPath = Join-Path $targetDir ("{0}-ed01-latency.json" -f $dateTag)

$memoryProbeResult = $null
if ($MemoryProbe) {
    $maxEstimate = ($samples | Measure-Object -Property total_core_estimate_bytes -Maximum).Maximum
    $memoryProbeResult = [ordered]@{
        max_core_estimate_bytes = [int64]$maxEstimate
        idle_budget_bytes = 300MB
        idle_30min_growth_pct = $null
        note = '30-minute idle growth requires manual/RC-3 observation'
    }
}

$report = [ordered]@{
    generated_at = (Get-Date).ToString('o')
    machine = $machine
    cargo_profile = 'release'
    fixture = [ordered]@{
        path = $fixture
        size_bytes = $FileSizeBytes
        bom = $true
        mixed_line_endings = $true
    }
    input_mode = $InputMode
    runs = $Runs
    warmup_runs = $WarmupRuns
    sample_count = $samples.Count
    cold_start_excluded = $samples.Count - $nonCold.Count
    cold_start_rule = 'first 5s or first 120 samples, whichever comes first (recorded, not gated)'
    gate_budget_us = $gateBudgetUs
    gate_pass = $gatePass
    gate_enforced = $gateEnforced
    stats = [ordered]@{
        overall = $overall
        by_origin = $statsByOrigin
    }
    memory_probe = $memoryProbeResult
    render_receipt = 'core_only samples; end-to-end render p95 requires RC-1 real frontend'
}
$report | ConvertTo-Json -Depth 8 | Set-Content -Path $reportPath -Encoding utf8
Write-Output ("ED-01 latency report: {0}" -f $reportPath)
Write-Output ("overall p95={0}us gate_pass={1} gate_enforced={2}" -f $overall.p95_us, $gatePass, $gateEnforced)
if ($useExploratory -and -not $AllowNonReferenceMachine) { exit 2 }
exit 0
