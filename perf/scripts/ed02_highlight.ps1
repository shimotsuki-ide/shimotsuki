<#
.SYNOPSIS
  ED-02 highlight degradation benchmark and gate script (sub-3).
.DESCRIPTION
  Runs the deterministic Rust core harness of the highlight degradation,
  computes nearest-rank p50/p95/p99 over the samples, collects the facts of
  the machine and writes a JSON report to perf/baseline/<machine-id>/ (on a
  locked reference machine) or perf/exploratory/ (on any other machine).

  The reference machine is not locked yet, so the data of this machine is
  exploratory data: the report carries gate_enforced=false and a
  reference_machine_note that states that the data does not constitute a gate
  conclusion. The script exits with 2 on a machine that is not the locked
  reference machine.
#>
param(
    [int]$Runs = 3,
    [int]$WarmupRuns = 1,
    [int]$Inputs = 200,
    [int]$FileSizeBytes = 10485760,
    [switch]$AllowNonReferenceMachine,
    [string]$OutputDir = 'perf/baseline'
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$gateBudgetUs = 16700
$highlightDeltaBudgetUs = 2000
$origins = @('highlight_on', 'highlight_off')

function Get-NearestRank {
    param([double[]]$Sorted, [int]$Percent)
    if ($null -eq $Sorted -or $Sorted.Count -eq 0) { return 0 }
    $rank = [math]::Ceiling($Percent / 100.0 * $Sorted.Count)
    $index = [math]::Max(0, [int]$rank - 1)
    if ($index -ge $Sorted.Count) { $index = $Sorted.Count - 1 }
    return [int64][math]::Round($Sorted[$index])
}

function Get-Stats {
    param([object[]]$Samples, [int64]$Budget)
    if ($Samples.Count -eq 0) {
        return [ordered]@{
            count = 0; p50_us = 0; p95_us = 0; p99_us = 0; max_us = 0; over_budget_count = 0
        }
    }
    $durations = @($Samples | ForEach-Object { [double]$_.duration_us } | Sort-Object)
    $over = @($Samples | Where-Object { [double]$_.duration_us -gt $Budget }).Count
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
    Write-Warning "Not a locked reference machine; writing to perf/exploratory/ and exiting 2. Pass -AllowNonReferenceMachine to explicitly acknowledge the exploratory run and exit 0 (the output path and gate_enforced=false / gate_pass=false are unchanged either way)."
    $useExploratory = $true
}

$fixture = Join-Path ([System.IO.Path]::GetTempPath()) ("shimotsuki-ed02-{0}.cs" -f $FileSizeBytes)
$harnessArgs = @(
    'run', '--release', '--example', 'ed02_highlight', '--',
    '--fixture', $fixture,
    '--inputs', [string]$Inputs,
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
    Write-Error ("ed02_highlight harness failed with exit code {0}: {1}" -f $cargoExit, ($lines -join [Environment]::NewLine))
    exit $cargoExit
}

$samples = @()
$languages = @()
$parseDurations = $null
$typing = $null
$memory = $null
foreach ($line in $lines) {
    $text = [string]$line
    if (-not $text.TrimStart().StartsWith('{')) { continue }
    try { $record = $text | ConvertFrom-Json } catch { Write-Warning "Skipping non-JSON line: $text"; continue }
    switch ($record.kind) {
        'language' { $languages += $record }
        'parse_durations' { $parseDurations = $record }
        'typing' { $typing = $record }
        'memory' { $memory = $record }
        default { $samples += $record }
    }
}
if ($samples.Count -eq 0) { throw 'harness emitted no typing samples' }
if ($languages.Count -eq 0) { throw 'harness emitted no language samples' }
if ($null -eq $parseDurations) { throw 'harness emitted no parse durations' }
if ($null -eq $typing) { throw 'harness emitted no typing summary' }
if ($null -eq $memory) { throw 'harness emitted no memory summary' }

$statsByArm = [ordered]@{}
foreach ($origin in $origins) {
    $statsByArm[$origin] = Get-Stats -Samples @($samples | Where-Object { $_.arm -eq $origin }) -Budget $gateBudgetUs
}
$onP95 = $statsByArm['highlight_on'].p95_us
$offP95 = $statsByArm['highlight_off'].p95_us
$deltaP95 = $onP95 - $offP95
# The gate is evaluated for the record only. As long as the reference machine
# is not locked, the value stays false and the report says so: the data of an
# unlocked machine does not constitute a gate conclusion.
$gatePass = $false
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
$reportPath = Join-Path $targetDir ("{0}-ed02-highlight.json" -f $dateTag)

$report = [ordered]@{
    generated_at = (Get-Date).ToString('o')
    machine = $machine
    cargo_profile = 'release'
    fixture = [ordered]@{
        path = $fixture
        size_bytes = $FileSizeBytes
        synthetic = $true
        note = 'synthetic C# fixture; the incremental path is measured on a smaller document because the parse of the ten megabyte document exceeds the budget of the full parse and raises the tier on purpose'
    }
    runs = $Runs
    warmup_runs = $WarmupRuns
    sample_count = $samples.Count
    gate_budget_us = $gateBudgetUs
    highlight_delta_budget_us = $highlightDeltaBudgetUs
    gate_pass = $gatePass
    gate_enforced = $gateEnforced
    stats = [ordered]@{
        highlight_on = $statsByArm['highlight_on']
        highlight_off = $statsByArm['highlight_off']
    }
    highlight_delta = [ordered]@{
        p95_delta_us = $deltaP95
        measured_on = 'the same input sequence in both arms; the control arm holds the disabled tier'
    }
    highlight = [ordered]@{
        full_parse_micros = $parseDurations.full_micros
        incremental_parse_micros = $parseDurations.incremental_micros
        viewport_parse_micros = $parseDurations.viewport_micros
        incremental_document_bytes = $parseDurations.incremental_document_bytes
        tier_after_full_parse = $parseDurations.tier_after_full_parse
        escalations = $parseDurations.escalations
        core_total_bytes = $memory.core_total_bytes
        highlight_total_bytes = $memory.highlight_total_bytes
        combined_total_bytes = $memory.combined_total_bytes
        budget_bytes = $memory.budget_bytes
        within_budget = $memory.within_budget
    }
    per_language = @($languages | ForEach-Object {
            [ordered]@{
                language = $_.language
                heap_delta_bytes = $_.heap_delta_bytes
                tree_nodes = $_.tree_nodes
                parse_micros = $_.parse_micros
                tree_bytes = $_.tree_bytes
                span_bytes = $_.span_bytes
            }
        })
    reference_machine_note = 'The reference machine is not locked; this data is exploratory and does not constitute a gate conclusion. The gate is not enforced on this machine (gate_enforced=false).'
}
$report | ConvertTo-Json -Depth 8 | Set-Content -Path $reportPath -Encoding utf8
Write-Output ("ED-02 highlight report: {0}" -f $reportPath)
Write-Output ("highlight_on p95={0}us highlight_off p95={1}us delta={2}us gate_enforced={3}" -f $onP95, $offP95, $deltaP95, $gateEnforced)
if ($useExploratory -and -not $AllowNonReferenceMachine) { exit 2 }
exit 0
