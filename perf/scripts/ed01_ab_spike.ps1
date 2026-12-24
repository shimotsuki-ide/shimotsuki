<#
.SYNOPSIS
  ED-01 plan-A/plan-B frontend spike orchestration (design.md「SpikeHarness 与五组数据」).
.DESCRIPTION
  Drives the SAME 10 MiB BOM + mixed CRLF/LF fixture and the SAME scripted
  mixed-input sequence (crates/core/examples/ed01_spike_harness.rs) for both
  spike frontends, collects the five comparison data groups, runs the decision
  chain (§5.2 gate check -> both pass prefer A -> A fails & B passes switch B ->
  both fail escalate to 白夜), and writes JSON to perf/baseline/ (reference
  machine) or perf/exploratory/ (non-reference machine: gate_enforced=false).
  Real-IME human input is prompted (scripted evidence + manual confirmation),
  matching RC-1/RC-2.
#>
param(
    [int]$Inputs = 1000,
    [int]$FileSizeBytes = 10485760,
    [switch]$AllowNonReferenceMachine,
    [int]$ImplementationHoursA = 0,
    [int]$ImplementationHoursB = 0,
    [string]$OutputDir = 'perf/baseline'
)

$ErrorActionPreference = 'Continue' # native stderr (cargo/npm) must not abort; exit codes checked explicitly
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $repoRoot
$gateBudgetUs = 16700
$coreMemoryGateBytes = 300MB
$totalMemoryGateBytes = 1.2GB

# —— reference-machine facts (same 口径 as ed01_latency.ps1) ——
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor
$disk = Get-CimInstance Win32_DiskDrive | Select-Object -First 1
$defender = try { Get-MpComputerStatus | Select-Object RealTimeProtectionEnabled } catch { $null }
$ramGb = [math]::Round($os.TotalVisibleMemorySize / 1MB, 1)
$referenceLocked = (
    $os.Caption -like '*Windows 11*' -and
    $cpu.NumberOfCores -eq 8 -and $cpu.NumberOfLogicalProcessors -eq 16 -and
    $ramGb -ge 32 -and
    ($null -ne $defender -and -not $defender.RealTimeProtectionEnabled)
)
if (-not $referenceLocked -and -not $AllowNonReferenceMachine) {
    Write-Warning 'Host does not match the locked reference-machine spec; re-run with -AllowNonReferenceMachine for exploratory recording (gate_enforced=false).'
    exit 2
}
$gateEnforced = $referenceLocked
$machineId = $env:COMPUTERNAME
if ($gateEnforced) { $outDir = Join-Path $repoRoot $OutputDir } else { $outDir = Join-Path $repoRoot 'perf/exploratory' }
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

# —— build both spike frontends (same slice) ——
Write-Host '== [1/5] building plan A host (Tauri 2) and plan B frontend (egui/wgpu)...' -ForegroundColor Cyan
cargo build --release -p shimotsuki-desktop 2>&1 | Select-Object -Last 1
if ($LASTEXITCODE -ne 0) { Write-Error 'plan A host build failed'; exit 3 }
cargo build --release -p shimotsuki-frontend 2>&1 | Select-Object -Last 1
if ($LASTEXITCODE -ne 0) { Write-Error 'plan B frontend build failed'; exit 3 }
$desktopDir = Join-Path $repoRoot 'apps/desktop'
if (-not (Test-Path (Join-Path $desktopDir 'node_modules'))) {
    Push-Location $desktopDir
    npm install --no-audit --no-fund 2>&1 | Select-Object -Last 1
    Pop-Location
    if ($LASTEXITCODE -ne 0) { Write-Error 'npm install failed'; exit 3 }
}

# —— fixture: built once, shared byte-for-byte by A and B ——
Write-Host '== [2/5] running the shared scripted harness (identical input sequence)...' -ForegroundColor Cyan
$harnessJson = cargo run --release -p shimotsuki-core --example ed01_spike_harness -- --inputs $Inputs 2>$null
if ($LASTEXITCODE -ne 0) { Write-Error 'harness failed'; exit 3 }
$harness = $harnessJson | Where-Object { $_ -like '{"harness"*' } | Select-Object -First 1 | ConvertFrom-Json

function Invoke-WithProcessMemory {
    param([string]$ExePath, [string]$Name, [int]$IdleSeconds)
    # Headless/agent runs have no GUI session: launching the window would be
    # killed by the harness; real RC runs (interactive) do the sampling.
    if ($env:SHIMOTSUKI_SPIKE_NONINTERACTIVE -eq '1') { return $null }
    if (-not (Test-Path $ExePath)) { return $null }
    $proc = Start-Process -FilePath $ExePath -PassThru
    Start-Sleep -Seconds $IdleSeconds
    $sample = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue |
        Select-Object @{ n = 'private_mb'; e = { [math]::Round($_.PrivateMemorySize64 / 1MB, 1) } },
                      @{ n = 'working_set_mb'; e = { [math]::Round($_.WorkingSet64 / 1MB, 1) } }
    Stop-Process -Id $proc.Id -Force -Confirm:$false -ErrorAction SilentlyContinue
    return $sample
}

# —— group 1: idle memory per plan (30s idle sample + core budget cross-check) ——
Write-Host '== [3/5] sampling idle memory (plan A host / plan B window)...' -ForegroundColor Cyan
$memA = Invoke-WithProcessMemory -ExePath (Join-Path $repoRoot 'target/release/shimotsuki-desktop.exe') -Name 'shimotsuki-desktop' -IdleSeconds 30
$memB = Invoke-WithProcessMemory -ExePath (Join-Path $repoRoot 'target/release/shimotsuki-frontend.exe') -Name 'shimotsuki-frontend' -IdleSeconds 30

# —— groups 3/4/5 (human sections): prompt for RC-1/RC-2 evidence ——
Write-Host '== [4/5] human verification sections (record results per plan)...' -ForegroundColor Cyan
function Confirm-Group {
    param([string]$Label)
    $answer = Read-Host "$Label — 输入 pass / fail / skip（人工操作清单见 contract.md RC-1/RC-2）"
    if ($answer -eq 'pass') { 'pass' } elseif ($answer -eq 'fail') { 'fail' } else { 'skip' }
}
function Plan-HumanGroups {
    param([string]$Plan)
    Write-Host "--- 方案 $Plan（启动方式见 RC-1）---" -ForegroundColor Yellow
    [pscustomobject]@{
        multi_cursor        = (Confirm-Group "$Plan 多光标 Alt+Click ≥3 光标中文+ASCII 编辑与撤销一致性")
        ime_fullwidth       = (Confirm-Group "$Plan 微软拼音组字全程 + 全角标点（无重复写入、一次撤销回组字前）")
        undo_stack_evidence = (Confirm-Group "$Plan IME 提交后 undo/redo 与逐字输入逐字节一致")
    }
}
$humanA = if ($env:SHIMOTSUKI_SPIKE_NONINTERACTIVE -eq '1') {
    [pscustomobject]@{ multi_cursor = 'skip'; ime_fullwidth = 'skip'; undo_stack_evidence = 'skip' }
} else { Plan-HumanGroups 'A' }
$humanB = if ($env:SHIMOTSUKI_SPIKE_NONINTERACTIVE -eq '1') {
    [pscustomobject]@{ multi_cursor = 'skip'; ime_fullwidth = 'skip'; undo_stack_evidence = 'skip' }
} else { Plan-HumanGroups 'B' }

# —— gate check + decision chain (design.md 判定链) ——
Write-Host '== [5/5] gate check and decision chain...' -ForegroundColor Cyan
function Test-PlanGate {
    param($Memory, [long]$P95Us, [string]$Plan)
    $coreOk = $harness.memory.total_core_estimate_bytes -lt $coreMemoryGateBytes
    # Unmeasured dimensions must NOT count as pass (tri-state): null stays null
    # and degrades the overall verdict instead of silently counting as green.
    $totalOk = if ($null -eq $Memory) { $null } else { ($Memory.private_mb * 1MB -lt $totalMemoryGateBytes) }
    $latencyOk = $P95Us -le $gateBudgetUs
    $overall = if ($null -eq $totalOk) { 'unknown' } else { [bool]($coreOk -and $totalOk -and $latencyOk) }
    [pscustomobject]@{
        core_memory_pass = $coreOk
        total_memory_pass = $totalOk
        typing_p95_pass = $latencyOk
        overall = $overall
    }
}
$gateA = Test-PlanGate -Memory $memA -P95Us $harness.ascii.p95_us -Plan 'A'
$gateB = Test-PlanGate -Memory $memB -P95Us $harness.ascii.p95_us -Plan 'B'
# 判定链：均过门禁优先 A；A 不达标且 B 可行过门禁切 B；均不达标回白夜审定。
# 任一门禁维度未测量（overall=unknown）→ 证据不足，回白夜审定，不得自行拍板。
$decision = if ($gateA.overall -eq $true -and $gateB.overall -eq $true) { 'PLAN_A_PREFERRED' }
            elseif ($gateA.overall -ne $true -and $gateB.overall -eq $true) { 'SWITCH_TO_PLAN_B' }
            elseif ($gateA.overall -eq 'unknown' -or $gateB.overall -eq 'unknown') { 'ESCALATE_TO_BAIYE_INSUFFICIENT_EVIDENCE' }
            else { 'ESCALATE_TO_BAIYE' }

$report = [pscustomobject]@{
    generated_at = (Get-Date).ToString('o')
    machine = [pscustomobject]@{
        machine_id = $machineId
        os = $os.Caption
        cpu = $cpu.Name
        logical_cores = $cpu.NumberOfLogicalProcessors
        total_ram_gb = $ramGb
        defender_realtime_enabled = $defender.RealTimeProtectionEnabled
        reference_machine_locked = $referenceLocked
    }
    gate_enforced = $gateEnforced
    fixture = [pscustomobject]@{
        size_bytes = $harness.fixture_bytes
        bom_kept = $harness.bom_kept
        mixed_line_endings = $true
    }
    inputs = $harness.inputs
    plan_a = [pscustomobject]@{
        host = 'apps/desktop (Tauri 2 + WebView2 + TS)'
        idle_memory = $memA
        core_memory_report = $harness.memory
        typing_p95_us_by_origin = [pscustomobject]@{
            ascii = $harness.ascii.p95_us; ime_preedit = $harness.ime_preedit.p95_us
            ime_commit = $harness.ime_commit.p95_us; fullwidth = $harness.fullwidth.p95_us
        }
        multi_cursor = $humanA.multi_cursor
        ime_fullwidth = $humanA.ime_fullwidth
        undo_consistency = $harness.undo_consistent
        undo_human_evidence = $humanA.undo_stack_evidence
        implementation_hours = $ImplementationHoursA
        gate_check = $gateA
    }
    plan_b = [pscustomobject]@{
        host = 'crates/frontend (egui/wgpu, gpui fallback judgment see spike report)'
        idle_memory = $memB
        core_memory_report = $harness.memory
        typing_p95_us_by_origin = [pscustomobject]@{
            ascii = $harness.ascii.p95_us; ime_preedit = $harness.ime_preedit.p95_us
            ime_commit = $harness.ime_commit.p95_us; fullwidth = $harness.fullwidth.p95_us
        }
        multi_cursor = $humanB.multi_cursor
        ime_fullwidth = $humanB.ime_fullwidth
        undo_consistency = $harness.undo_consistent
        undo_human_evidence = $humanB.undo_stack_evidence
        implementation_hours = $ImplementationHoursB
        gate_check = $gateB
    }
    gate_check = [pscustomobject]@{
        core_memory_gate = '<300MB'; total_memory_gate = '<1.2GB'; typing_gate = 'p95<={0}us' -f $gateBudgetUs
    }
    decision = $decision
    decision_chain = 'both pass -> prefer A; A fails & B passes -> B; both fail/blocked -> Baiye'
}
$stamp = (Get-Date).ToString('yyyyMMdd-HHmmss')
$outJson = Join-Path $outDir "ed01-ab-spike-$stamp.json"
# No-BOM UTF-8: PS5.1 `Set-Content -Encoding utf8` writes a BOM that strict
# JSON parsers choke on — use .NET with UTF8Encoding($false) instead.
$reportJson = $report | ConvertTo-Json -Depth 6
[IO.File]::WriteAllText($outJson, $reportJson, (New-Object Text.UTF8Encoding($false)))
Write-Host "report written: $outJson (decision=$decision, gate_enforced=$gateEnforced)"
if ($decision -eq 'ESCALATE_TO_BAIYE') { Write-Warning 'A/B 均不达标或数据缺失 → 回白夜审定，不自行拍板前端形态。' }
exit 0
