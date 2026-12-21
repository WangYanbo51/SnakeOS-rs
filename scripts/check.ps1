param(
    [double]$Timeout = 45,
    [switch]$SkipBuild
)
# One-command baseline regression for SnakeOS-rs.
# Builds loader + kernel, then boots and asserts both interrupt backends:
#   1. uefi-disk : build/esp.img under OVMF (legacy PIC/PIT backend)
#   2. uefi-iso  : build/SnakeOS.iso under OVMF CD-ROM (APIC-only + x2APIC)
#   3. bios-iso  : build/SnakeOS.iso under SeaBIOS El Torito (legacy PIC/PIT)
#   4. bios-apic : same BIOS ISO, no fw_cfg hint (auto -> APIC/xAPIC)
#   5. uefi-highmem : UEFI disk with 5 GiB RAM (allocator > 4 GiB page + heap)
#   6. acpi-poweroff / acpi-reboot : ACPI shutdown/reset on APIC-only backend
# Logs and screenshots are kept in build\baseline\.
# Usage: scripts\check.ps1 [-Timeout 45] [-SkipBuild]
$ErrorActionPreference = "Continue"  # cargo writes progress to stderr

$root = Split-Path -Parent $PSScriptRoot
$env:RUSTUP_HOME = Join-Path $root ".toolchain\rustup"
$env:CARGO_HOME = Join-Path $root ".toolchain\cargo"
$cargo = Join-Path $root ".toolchain\cargo\bin\cargo.exe"

# The helper scripts only need the Python standard library; any Python 3 works.
$pyExe = $null
$pyArgs = @()
foreach ($cand in @("py", "python")) {
    $cmd = Get-Command $cand -ErrorAction SilentlyContinue
    if ($cmd) {
        $pyExe = $cmd.Source
        if ($cand -eq "py") { $pyArgs = @("-3.15") }
        break
    }
}
if (-not $pyExe) {
    $fallback = "C:\Users\WYB51\AppData\Local\Python\pythoncore-3.15-64\python.exe"
    if (Test-Path $fallback) { $pyExe = $fallback }
}
if (-not $pyExe) {
    Write-Host "[baseline] FAIL: Python 3 not found in PATH"
    exit 1
}

if (-not $SkipBuild -and -not (Test-Path $cargo)) {
    Write-Host "[baseline] FAIL: cargo not found: $cargo"
    exit 1
}

$runner = Join-Path $root "scripts\run-qemu.py"
$buildDir = Join-Path $root "build"
$baseline = Join-Path $buildDir "baseline"
if (Test-Path $baseline) { Remove-Item -Recurse -Force $baseline }
New-Item -ItemType Directory -Force -Path $baseline | Out-Null

function Invoke-Capture {
    param(
        [string]$Exe,
        [string[]]$Arguments,
        [string]$LogPath
    )
    $lines = & $Exe @Arguments 2>&1 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $text = ($lines -join "`n")
    if ($LogPath) { Set-Content -Path $LogPath -Value $text -Encoding UTF8 }
    return @{ ExitCode = $code; Text = $text }
}

function Test-Marker {
    param(
        [string]$Text,
        [string]$Pattern
    )
    return [bool]($Text -match $Pattern)
}

$failed = $false
$summary = New-Object System.Collections.ArrayList
$timeoutText = $Timeout.ToString([System.Globalization.CultureInfo]::InvariantCulture)

Push-Location $root
try {
    if (-not $SkipBuild) {
        Write-Host "[baseline] building snake-loader (x86_64-unknown-uefi)..."
        $b1 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-loader.log") `
            -Arguments @("build", "--release", "-p", "snake-loader", "--target", "x86_64-unknown-uefi")
        Write-Host "[baseline] building snake-kernel (x86_64-unknown-none)..."
        $b2 = Invoke-Capture -Exe $cargo -LogPath (Join-Path $baseline "build-kernel.log") `
            -Arguments @("build", "--release", "-p", "snake-kernel", "--target", "x86_64-unknown-none")
        if ($b1.ExitCode -ne 0 -or $b2.ExitCode -ne 0) {
            Write-Host "[baseline] FAIL: build failed (loader exit $($b1.ExitCode), kernel exit $($b2.ExitCode))"
            if ($b1.ExitCode -ne 0) {
                ($b1.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
            }
            if ($b2.ExitCode -ne 0) {
                ($b2.Text -split "`n" | Select-Object -Last 15) | ForEach-Object { Write-Host ("  " + $_) }
            }
            exit 1
        }
    } else {
        Write-Host "[baseline] skipping cargo build (-SkipBuild)"
    }

    $modes = @(
        @{
            Name = "uefi-disk"
            Label = "UEFI disk image (OVMF + virtio-blk, legacy PIC/PIT)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "legacy"
            Hint = "legacy"
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "uefi-iso"
            Label = "UEFI ISO (OVMF + CD-ROM, APIC-only, x2APIC)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "apic"
            Hint = "apic"
            X2Apic = $true
            HighMem = $false
            RunArgs = @("--iso", "--keys", "--timeout", $timeoutText, "--irq", "apic", "--x2apic")
        },
        @{
            Name = "bios-iso"
            Label = "BIOS ISO (SeaBIOS + El Torito floppy, legacy PIC/PIT)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "legacy"
            Hint = "legacy"
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText, "--irq", "legacy")
        },
        @{
            Name = "bios-apic"
            Label = "BIOS ISO (SeaBIOS + El Torito floppy, auto -> APIC)"
            Source = "BIOS"
            Kind = "BIOS"
            Backend = "apic"
            Hint = $null
            X2Apic = $false
            HighMem = $false
            RunArgs = @("--bios", "--keys", "--timeout", $timeoutText)
        },
        @{
            Name = "uefi-highmem"
            Label = "UEFI disk (OVMF, 5 GiB RAM, bitmap allocator > 4 GiB + kernel heap)"
            Source = "UEFI"
            Kind = "UEFI"
            Backend = "legacy"
            Hint = "legacy"
            X2Apic = $false
            HighMem = $true
            RunArgs = @("--keys", "--timeout", $timeoutText, "--irq", "legacy", "--mem", "5G")
        }
    )

    foreach ($mode in $modes) {
        $name = $mode.Name
        Write-Host ""
        Write-Host "[baseline] running $name : $($mode.Label)"

        $logPath = Join-Path $baseline "$name.log"
        $runArgs = @($runner) + $mode.RunArgs
        $r = Invoke-Capture -Exe $pyExe -Arguments $runArgs -LogPath $logPath
        $text = $r.Text

        $serial = Join-Path $buildDir "serial.log"
        if (Test-Path $serial) {
            Copy-Item $serial (Join-Path $baseline "$name.serial.log") -Force
        }
        foreach ($shot in @("screen-1", "screen-2")) {
            $src = Join-Path $buildDir "$shot.png"
            if (Test-Path $src) {
                Copy-Item $src (Join-Path $baseline "$name-$shot.png") -Force
            }
        }

        $checks = New-Object System.Collections.ArrayList
        [void]$checks.Add(@{ Name = "QEMU runner exit 0"; Pass = ($r.ExitCode -eq 0) })
        if ($mode.Kind -eq "UEFI") {
            [void]$checks.Add(@{
                Name = "uefi-rs loader banner"
                Pass = (Test-Marker $text "\[loader\] SnakeOS-rs loader \(uefi-rs\)")
            })
            [void]$checks.Add(@{
                Name = "ExitBootServices reached"
                Pass = (Test-Marker $text "\[loader\] exiting boot services\.\.\.")
            })
            [void]$checks.Add(@{
                Name = "loader loaded high-half ELF (entry 0xffff800004000000 / phys 0x4000000)"
                Pass = (Test-Marker $text "\[loader\] kernel\.elf: \d+ bytes, entry 0xffff800004000000 \(phys 0x4000000\), \d+ segment\(s\)")
            })
        } else {
            [void]$checks.Add(@{
                Name = "BIOS stage2 banner"
                Pass = (Test-Marker $text "\[bios\] SnakeOS-rs BIOS loader \(stage2\)")
            })
            [void]$checks.Add(@{
                Name = "BIOS entered long mode"
                Pass = (Test-Marker $text "\[bios\] long mode, boot config ready; entering kernel")
            })
        }
        [void]$checks.Add(@{ Name = "kernel GDT/IDT installed"; Pass = (Test-Marker $text "\[kernel\] own GDT and IDT installed") })
        [void]$checks.Add(@{
            Name = "own page tables active (NX=1 WP=1)"
            Pass = (Test-Marker $text "\[kernel\] paging: own page tables active, cr3 0x[0-9a-f]+, pml4 0x[0-9a-f]+, \d+ table pages, \d+ x 2MiB \+ \d+ x 4KiB mappings, NX=1 WP=1")
        })
        $probes = @(
            @{ Name = "page protection: .text not writable";   Pattern = "paging: probe \.text write\s+ok \(err=0x3 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: .rodata not writable"; Pattern = "paging: probe \.rodata write\s+ok \(err=0x3 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: .data not executable"; Pattern = "paging: probe \.data execute\s+ok \(err=0x11 cr2=0x[0-9a-f]+\)" },
            @{ Name = "page protection: NULL page fault";      Pattern = "paging: probe NULL write\s+ok \(err=0x2 cr2=0x0\)" },
            @{ Name = "page protection: stack guard fault";    Pattern = "paging: probe stack guard write\s+ok \(err=0x2 cr2=0x[0-9a-f]+\)" }
        )
        foreach ($p in $probes) {
            [void]$checks.Add(@{ Name = $p.Name; Pass = (Test-Marker $text $p.Pattern) })
        }
        [void]$checks.Add(@{
            Name = "protection self-test 5/5"
            Pass = (Test-Marker $text "\[kernel\] paging: protection self-test ok \(5/5 faults caught\)")
        })

        # ---- physical bitmap allocator + kernel heap -------------------------
        [void]$checks.Add(@{
            Name = "bitmap allocator self-test ok (incl. DMA region)"
            Pass = (Test-Marker $text "\[kernel\] mem: allocator self-test ok \(single, contiguous 4p, below-4G, above-4G, DMA, double-free, accounting\)")
        })
        [void]$checks.Add(@{
            Name = "DMA constrained region below 4 GiB (phys + direct-map virt)"
            Pass = (Test-Marker $text "\[kernel\] mem: dma region ok \(3 contiguous pages at phys 0x[0-9a-f]+, virt 0xffff8000[0-9a-f]+; aligned 2p at 0x[0-9a-f]+; below 4 GiB\)")
        })
        [void]$checks.Add(@{
            Name = "bitmap allocator ready (regions/pages/max phys)"
            Pass = (Test-Marker $text "\[kernel\] mem: bitmap allocator ready, \d+ region\(s\), \d+ MiB usable \(\d+ low / \d+ high pages\), \d+ free pages, max phys 0x[0-9a-f]+")
        })
        if ($mode.HighMem) {
            [void]$checks.Add(@{
                Name = "high memory: page above 4 GiB allocated, written, freed"
                Pass = (Test-Marker $text "\[kernel\] mem: high memory ok \(page at 0x[0-9a-f]+ above 4 GiB\)")
            })
        } else {
            [void]$checks.Add(@{
                Name = "high memory test skipped (no RAM above 4 GiB)"
                Pass = (Test-Marker $text "\[kernel\] mem: high memory test skipped \(no RAM above 4 GiB in map\)")
            })
        }
        [void]$checks.Add(@{
            Name = "kernel heap self-test ok (Box/Vec/String/align/leak-free)"
            Pass = (Test-Marker $text "\[kernel\] heap: self-test ok \(Box, Vec 2048 growth, String fmt, 64-byte align, 256x churn reuse, leak-free\); \d+ KiB reserved in 1 segment\(s\), 0 live byte\(s\)")
        })

        # ---- kernel threads + cooperative scheduler (stage 3a) --------------
        [void]$checks.Add(@{
            Name = "thread: scheduler ready (boot thread + idle, 32 KiB stacks, guard pages)"
            Pass = (Test-Marker $text "\[kernel\] thread: scheduler ready \(boot thread tid 1, idle tid 2, 32 KiB stacks, guard pages\)")
        })
        [void]$checks.Add(@{
            Name = "thread: context switch (4 workers, 4-way interleaving, stacks isolated, nested child)"
            Pass = (Test-Marker $text "\[kernel\] thread: context switch ok \(4 workers x 1000 yields, total 4001, 4-way interleaving, 5 stacks isolated, nested child ok\)")
        })
        [void]$checks.Add(@{
            Name = "thread: self-test ok (stacks/TCBs reclaimed, double join rejected)"
            Pass = (Test-Marker $text "\[kernel\] thread: self-test ok \(live threads 2, stacks reclaimed 163840/163840 bytes, [1-9]\d* switches, double join rejected\)")
        })
        [void]$checks.Add(@{
            Name = "thread: tick preemption between non-yielding busy threads"
            Pass = (Test-Marker $text "\[kernel\] thread: preemption ok \(2 busy threads, counters [1-9]\d*/[1-9]\d*, [1-9]\d* switches, 50 ticks\)")
        })
        [void]$checks.Add(@{
            Name = "thread: FPU/SSE state preserved across preemption"
            Pass = (Test-Marker $text "\[kernel\] thread: fpu state ok \(2 f64 threads, [1-9]\d*/[1-9]\d* checks, 0 mismatches\)")
        })
        [void]$checks.Add(@{
            Name = "thread: blocking sleep wakes on time, idle thread runs meanwhile"
            Pass = (Test-Marker $text "\[kernel\] thread: sleep/wake ok \(slept 50 ticks, woke after 5[0-2] ticks, idle loops [1-9]\d*\)")
        })
        [void]$checks.Add(@{
            Name = "thread: preemptive scheduler active (slice 5 ms, fxsave, blocking sleep)"
            Pass = (Test-Marker $text "\[kernel\] thread: preemptive scheduler active \(slice 5 ms, per-thread fxsave, blocking sleep\)")
        })
        [void]$checks.Add(@{
            Name = "thread: stack guard page (non-present write fault caught, stack WB RW NX, unmapped on join)"
            Pass = (Test-Marker $text "\[kernel\] thread: stack guard ok \(guard page non-present, write fault err=0x2 caught, stack WB RW NX, unmapped on join\)")
        })
        [void]$checks.Add(@{
            Name = "thread: detach (auto-reap on exit, immediate reap after exit, misuse rejected)"
            Pass = (Test-Marker $text "\[kernel\] thread: detach ok \(auto-reaped on exit, immediate reap after exit, misuse rejected, stack reclaimed\)")
        })
        [void]$checks.Add(@{
            Name = "thread: tid churn (100 spawn/join, tids strictly increasing, stack slots reused, no heap growth)"
            Pass = (Test-Marker $text "\[kernel\] thread: tid churn ok \(100 threads spawned/joined, tids \d+\.\.\d+ strictly increasing, stack slots reused, no heap growth\)")
        })
        [void]$checks.Add(@{
            Name = "thread: mixed preemption stress (yield/sleep/spin/FPU/heap/nested children, 0 failures)"
            Pass = (Test-Marker $text "\[kernel\] thread: stress ok \(4 mixed threads, 20\d\d ticks, [1-9]\d* switches, [1-9]\d* f64 checks, [1-9]\d* heap churn, [1-9]\d* nested children, 0 failures\)")
        })

        # ---- synchronization primitives (stage 3c) ---------------------------
        [void]$checks.Add(@{
            Name = "sync: IRQ-safe spinlock (IF=0 held, recursive rejected, nested restore, 4-thread counter)"
            Pass = (Test-Marker $text "\[kernel\] sync: spinlock ok \(IF=0 held, recursive rejected, nested restore, 4 threads x 5000 increments = 20000\)")
        })
        [void]$checks.Add(@{
            Name = "sync: mutex (4 threads x 200 lock+yield increments, contention blocking ok)"
            Pass = (Test-Marker $text "\[kernel\] sync: mutex ok \(4 threads x 200 lock\+yield increments = 800, contention blocking ok\)")
        })
        [void]$checks.Add(@{
            Name = "sync: semaphore (2 producers + 2 consumers, 200 items, capacity 4, checksum ok)"
            Pass = (Test-Marker $text "\[kernel\] sync: semaphore ok \(2 producers \+ 2 consumers, 200 items, capacity 4, checksum ok\)")
        })
        [void]$checks.Add(@{
            Name = "sync: completion (timeout returned false, 2 waiters woken by complete)"
            Pass = (Test-Marker $text "\[kernel\] sync: completion ok \(timeout returned false after [1-9]\d* ticks, 2 waiters woken by complete\)")
        })
        [void]$checks.Add(@{
            Name = "sync: misuse guards (recursive spinlock, sleep-with-lock, mutex in IRQ detected)"
            Pass = (Test-Marker $text "\[kernel\] sync: misuse guards ok \(recursive spinlock, sleep-with-lock, mutex in IRQ context detected\)")
        })

        # ---- PCI/PCIe configuration space and enumeration (stage 4a) ---------
        [void]$checks.Add(@{
            Name = "pci: ECAM config access selected from ACPI MCFG"
            Pass = (Test-Marker $text "\[kernel\] pci: config access = ecam \(base 0x[0-9a-f]+, [1-9]\d* segment\(s\)\)")
        })
        [void]$checks.Add(@{
            Name = "pci: devices enumerated (MSI/MSI-X capability counts)"
            Pass = (Test-Marker $text "\[kernel\] pci: enumerated [1-9]\d* device\(s\) \(\d+ with MSI, \d+ with MSI-X\)")
        })
        [void]$checks.Add(@{
            Name = "pci: config self-test (ECAM vs legacy, BAR/cap sane)"
            Pass = (Test-Marker $text "\[kernel\] pci: config ok \(ecam vs legacy match, [1-9]\d* devices, BAR/cap sane\)")
        })

        # ---- device model, resource distribution, vector pool (stage 4b) ----
        [void]$checks.Add(@{
            Name = "device: model ready (MMIO/IO BAR regions distributed)"
            Pass = (Test-Marker $text "\[kernel\] device: model ready, [1-9]\d* device\(s\), [1-9]\d* MMIO region\(s\), \d+ IO region\(s\), \d+ bound, \d+ driver\(s\)")
        })
        [void]$checks.Add(@{
            Name = "device: self-test (vector pool, match rules, timeout helper)"
            Pass = (Test-Marker $text "\[kernel\] device: model ok \(vector pool 48\.\.63 alloc/free, match rules, timeout helper\)")
        })
        [void]$checks.Add(@{
            Name = "irq: vector registry (48..63 register/unregister, duplicate rejected)"
            Pass = (Test-Marker $text "\[kernel\] irq: vector registry ok \(48\.\.63 register/unregister, duplicate and out-of-range rejected\)")
        })

        # ---- DMA buffers and edu DMA round-trip (stage 4d) -------------------
        [void]$checks.Add(@{
            Name = "dma: buffer self-test (1/4/16 pages, aligned, <4 GiB, zero/readback, pool balanced)"
            Pass = (Test-Marker $text "\[kernel\] dma: buffer ok \(1/4/16 pages, aligned, <4 GiB, zero/readback, pool balanced\)")
        })
        [void]$checks.Add(@{
            Name = "dma: edu DMA round-trip (host->device->host, IRQ 0x100 acked)"
            Pass = (Test-Marker $text "\[kernel\] dma: edu copy ok \(256 bytes host->device->host via edu DMA, dma_mask 28-bit, irq 0x100 acked\)")
        })

        # ---- virtual memory wrapper: double map, PAT, RW/NX, SMEP/SMAP ------
        [void]$checks.Add(@{
            Name = "vmem: double mapping (direct map + 2 aliases)"
            Pass = (Test-Marker $text "\[kernel\] vmem: double mapping ok \(phys 0x[0-9a-f]+ via direct map \+ 2 vmem aliases\)")
        })
        [void]$checks.Add(@{
            Name = "vmem: PAT memory attributes WB/WT/UC-/UC/WC round-trip"
            Pass = (Test-Marker $text "\[kernel\] vmem: attributes ok \(5 types verified: WB/WT/UC-/UC/WC; PAT WC=1\)")
        })
        [void]$checks.Add(@{
            Name = "vmem: RO write + NX execute fault"
            Pass = (Test-Marker $text "\[kernel\] vmem: permissions ok \(RO write fault err=0x3, NX exec fault err=0x11\)")
        })
        [void]$checks.Add(@{
            Name = "CPU: SMEP/SMAP probes (faults + STAC bypass + toggles)"
            Pass = (Test-Marker $text "\[kernel\] cpu: SMEP/SMAP probes ok \(SMEP supported=1 exec fault err=0x11, SMAP supported=1 write fault err=0x3, STAC bypass, toggles verified\)")
        })
        [void]$checks.Add(@{
            Name = "paging: 2MiB split/merge round trip, table page reclaimed"
            Pass = (Test-Marker $text "\[kernel\] paging: 2MiB split/merge ok \(huge -> 4KiB override -> huge, table page reclaimed\)")
        })
        [void]$checks.Add(@{
            Name = "vmem: self-test ok"
            Pass = (Test-Marker $text "\[kernel\] vmem: self-test ok \(double mapping, attributes, RO/NX, SMEP/SMAP, split/merge\)")
        })
        [void]$checks.Add(@{
            Name = "CPU features reported (PAT WC, SMEP, SMAP enabled)"
            Pass = (Test-Marker $text "\[kernel\] cpu: features pat supported=1 wc=1, pcid supported=\d+ enabled=\d+, smep supported=1 enabled=1, smap supported=1 enabled=1")
        })
        [void]$checks.Add(@{
            Name = "framebuffer mapped in vmem MMIO window (WC, RW, NX)"
            Pass = (Test-Marker $text "\[kernel\] vmem: framebuffer mapped at 0xffffa[0-9a-f]+ \(phys 0x[0-9a-f]+, \d+ KiB, WC, RW, NX\)")
        })
        [void]$checks.Add(@{
            Name = "boot source = $($mode.Source)"
            Pass = (Test-Marker $text ("\[kernel\] boot source: " + $mode.Source))
        })
        [void]$checks.Add(@{ Name = "video mode reported"; Pass = (Test-Marker $text "\[kernel\] video: \d+x\d+ stride \d+ fmt ") })
        [void]$checks.Add(@{ Name = "back buffer allocated"; Pass = (Test-Marker $text "\[kernel\] back buffer: \d+ KiB") })
        [void]$checks.Add(@{ Name = "demo loop reached"; Pass = (Test-Marker $text "\[kernel\] entering demo loop") })

        # ---- ACPI tables (both backends parse them) --------------------------
        [void]$checks.Add(@{
            Name = "ACPI RSDP -> XSDT/RSDT parsed"
            Pass = (Test-Marker $text "\[kernel\] acpi: rsdp 0x[0-9a-f]+ rev \d+, (xsdt|rsdt) 0x[0-9a-f]+ \(\d+ tables\)")
        })
        [void]$checks.Add(@{
            Name = "ACPI MADT: LAPIC + IOAPIC + ISO count"
            Pass = (Test-Marker $text "\[kernel\] acpi: MADT lapic 0xfee00000, \d+ cpu\(s\), \d+ ioapic\(s\) @ 0xfec00000 gsi_base 0, \d+ iso\(s\)")
        })
        [void]$checks.Add(@{
            Name = "ACPI MADT ISO: ISA IRQ0 -> GSI2"
            Pass = (Test-Marker $text "\[kernel\] acpi: MADT ISO isa0 -> gsi2 flags 0x0")
        })
        [void]$checks.Add(@{
            Name = "ACPI FADT: PM1a_CNT/PM timer/reset/_S5 parsed"
            Pass = (Test-Marker $text "\[kernel\] acpi: FADT pm1a_cnt 0x604 len 2, pm_tmr 0x608, reset 0xcf9=0x[0-9a-f]+, s5 slp_typ=0")
        })
        [void]$checks.Add(@{
            Name = "ACPI MCFG: ECAM base parsed"
            Pass = (Test-Marker $text "\[kernel\] acpi: MCFG base 0x[0-9a-f]+ \(1 segment\(s\)\)")
        })
        [void]$checks.Add(@{
            Name = "ACPI HPET: MMIO mapped UC, counter enabled"
            Pass = (Test-Marker $text "\[kernel\] acpi: HPET base 0xfed00000, period \d+ ns \(\d+ MHz\), 3 timers, counter enabled")
        })

        # ---- IRQ/timer backend specific -------------------------------------
        if ($mode.Backend -eq "legacy") {
            [void]$checks.Add(@{
                Name = "fw_cfg hint = legacy (PIC/PIT)"
                Pass = (Test-Marker $text "\[kernel\] fw_cfg: irq mode hint `"legacy`"")
            })
            [void]$checks.Add(@{
                Name = "PIC remapped 0x20/0x28, PIT 1000 Hz, IRQ0/IRQ1 unmasked"
                Pass = (Test-Marker $text "\[kernel\] irq: PIC remapped to 0x20/0x28, PIT 1000 Hz, unmask IRQ0/IRQ1")
            })
            [void]$checks.Add(@{
                Name = "legacy backend: no APIC/LAPIC timer initialised"
                Pass = (-not (Test-Marker $text "irq: backend=apic|LAPIC timer calibrated|LAPIC timer \+ IOAPIC"))
            })
            [void]$checks.Add(@{
                Name = "irq: MSI skipped on legacy PIC backend"
                Pass = (Test-Marker $text "\[kernel\] irq: msi skipped \(legacy PIC backend\)")
            })
        } else {
            if ($mode.Hint) {
                [void]$checks.Add(@{
                    Name = "fw_cfg hint = apic (APIC-only)"
                    Pass = (Test-Marker $text "\[kernel\] fw_cfg: irq mode hint `"apic`"")
                })
            } else {
                [void]$checks.Add(@{
                    Name = "fw_cfg: no hint, auto-selected APIC"
                    Pass = (Test-Marker $text "\[kernel\] fw_cfg: no irq mode hint \(auto\)")
                })
            }
            $x2 = if ($mode.X2Apic) { "1" } else { "0" }
            [void]$checks.Add(@{
                Name = "APIC backend active (x2apic=$x2), 8259 masked"
                Pass = (Test-Marker $text ("\[kernel\] irq: backend=apic \(x2apic=" + $x2 + "\), LAPIC 0xfee00000 id \d+, SVR 0x12f spurious vec 47, 8259 masked"))
            })
            [void]$checks.Add(@{
                Name = "IOAPIC: GSI1 -> vector 33 (edge, high)"
                Pass = (Test-Marker $text "\[kernel\] apic: IOAPIC at 0xfec00000, \d+ redir entries, GSI1 -> vector 33 \(edge, high, dest \d+\)")
            })
            [void]$checks.Add(@{
                Name = "LAPIC timer calibrated via HPET/PM timer @ 1000 Hz"
                Pass = (Test-Marker $text "\[kernel\] apic: LAPIC timer calibrated [1-9]\d* counts/ms via (HPET|PM timer), divider 16, periodic 1000 Hz on vector 32")
            })
            [void]$checks.Add(@{
                Name = "APIC-only: PIC/PIT never initialised"
                Pass = (-not (Test-Marker $text "PIC remapped to 0x20/0x28|PIT 1000 Hz|60 fps PIT timer"))
            })
            [void]$checks.Add(@{
                Name = "irq: MSI delivered via QEMU edu (vector 48, 2 interrupts)"
                Pass = (Test-Marker $text "\[kernel\] irq: msi ok \(edu 1234:11e8 vector 48, 2 interrupts, msi-x (table ok|skipped \(no MSI-X device\))\)")
            })
        }
        [void]$checks.Add(@{
            Name = "PS/2 keyboard on IRQ1 (8042 flushed)"
            Pass = (Test-Marker $text "\[kernel\] input: PS/2 keyboard on IRQ1, 8042 output buffer flushed")
        })
        [void]$checks.Add(@{
            Name = "input: event queue self-test (FIFO, press/release, ps2/usb sources)"
            Pass = (Test-Marker $text "\[kernel\] input: event queue ok \(63 entries, full drops newest, FIFO, press/release, ps2/usb sources\)")
        })
        [void]$checks.Add(@{
            Name = "timer ticks alive (tick > 0)"
            Pass = (Test-Marker $text "\[kernel\] timer: ticks alive \(tick=[1-9]\d*\)")
        })
        [void]$checks.Add(@{
            Name = "no exceptions / unexpected IRQs"
            Pass = (-not (Test-Marker $text "!!! (CPU EXCEPTION|PAGE FAULT|PANIC) !!!|irq: unexpected vector"))
        })
        [void]$checks.Add(@{ Name = "4 key events decoded"; Pass = (Test-Marker $text "kernel decoded 4 key event\(s\)") })
        [void]$checks.Add(@{
            Name = "4 key releases decoded (press+release paired)"
            Pass = (Test-Marker $text "kernel decoded 4 key event\(s\) \(4 release\(s\), 0 other\)")
        })
        foreach ($k in @("Left", "Up", "Down", "Right")) {
            [void]$checks.Add(@{
                Name = "key event: $k"
                Pass = (Test-Marker $text ("key event: " + $k + " -> box "))
            })
        }
        [void]$checks.Add(@{
            Name = "key events carry press/release + source (ps2)"
            Pass = (Test-Marker $text "key event: Left -> box \d+,\d+ \(down, ps2\)" -and (Test-Marker $text "key event: Left -> box \d+,\d+ \(up, ps2\)"))
        })

        $diffVal = 0
        $diffPass = $false
        if ($text -match "pixels changed between shots:\s*(\d+)") {
            $diffVal = [int]$Matches[1]
            if ($diffVal -gt 500) { $diffPass = $true }
        }
        [void]$checks.Add(@{ Name = "frame changed (pixels > 500, got $diffVal)"; Pass = $diffPass })
        [void]$checks.Add(@{
            Name = "screen-1/2 PNG saved"
            Pass = ((Test-Path (Join-Path $baseline "$name-screen-1.png")) -and (Test-Path (Join-Path $baseline "$name-screen-2.png")))
        })

        $modePass = $true
        foreach ($c in $checks) {
            if ($c.Pass) {
                Write-Host ("  [PASS] " + $c.Name)
            } else {
                Write-Host ("  [FAIL] " + $c.Name)
                $modePass = $false
            }
        }
        if (-not $modePass) {
            $failed = $true
            Write-Host "  --- tail of $logPath ---"
            ($text -split "`n" | Select-Object -Last 20) | ForEach-Object { Write-Host ("  " + $_) }
        } else {
            Write-Host "  [OK] $name"
        }

        $status = "FAIL"
        if ($modePass) { $status = "PASS" }
        [void]$summary.Add(("{0,-9} {1}  (pixels changed: {2})" -f $name, $status, $diffVal))
    }

    # ---- ACPI poweroff / reboot through fw_cfg action hooks ----------------
    $actionModes = @(
        @{ Name = "acpi-poweroff"; Action = "poweroff" },
        @{ Name = "acpi-reboot"; Action = "reboot" }
    )
    foreach ($am in $actionModes) {
        $name = $am.Name
        $action = $am.Action
        Write-Host ""
        Write-Host "[baseline] running $name (ACPI $action on APIC-only backend, UEFI disk)"
        $logPath = Join-Path $baseline "$name.log"
        $runArgs = @($runner, "--irq", "apic", "--action", $action, "--timeout", $timeoutText)
        $r = Invoke-Capture -Exe $pyExe -Arguments $runArgs -LogPath $logPath
        $text = $r.Text
        $serial = Join-Path $buildDir "serial.log"
        if (Test-Path $serial) {
            Copy-Item $serial (Join-Path $baseline "$name.serial.log") -Force
        }

        $checks = New-Object System.Collections.ArrayList
        [void]$checks.Add(@{ Name = "QEMU runner exit 0"; Pass = ($r.ExitCode -eq 0) })
        [void]$checks.Add(@{
            Name = "QEMU exited cleanly on ACPI $action"
            Pass = (Test-Marker $text ("\[run\] ACPI " + $action + ": qemu exit=0, marker=yes"))
        })
        [void]$checks.Add(@{
            Name = "kernel reached ACPI $action hook"
            Pass = (Test-Marker $text ("\[kernel\] acpi: " + $action + " requested via fw_cfg"))
        })
        [void]$checks.Add(@{
            Name = "ACPI $action ran on APIC-only backend"
            Pass = (Test-Marker $text "\[kernel\] irq: backend=apic \(x2apic=0\)")
        })

        $actionPass = $true
        foreach ($c in $checks) {
            if ($c.Pass) {
                Write-Host ("  [PASS] " + $c.Name)
            } else {
                Write-Host ("  [FAIL] " + $c.Name)
                $actionPass = $false
            }
        }
        if (-not $actionPass) {
            $failed = $true
            Write-Host "  --- tail of $logPath ---"
            ($text -split "`n" | Select-Object -Last 20) | ForEach-Object { Write-Host ("  " + $_) }
        } else {
            Write-Host "  [OK] $name"
        }

        $status = "FAIL"
        if ($actionPass) { $status = "PASS" }
        [void]$summary.Add(("{0,-13} {1}  (QEMU exited 0)" -f $name, $status))
    }

    $resultWord = "FAIL"
    if (-not $failed) { $resultWord = "PASS" }

    Write-Host ""
    Write-Host "================ SnakeOS-rs baseline ================"
    Write-Host "time:   $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
    $commit = "unknown"
    $gitCmd = Get-Command git -ErrorAction SilentlyContinue
    if ($gitCmd) {
        $head = & git -C $root rev-parse --short HEAD 2>$null
        if ($LASTEXITCODE -eq 0 -and $head) { $commit = ($head | Select-Object -First 1) }
    }
    Write-Host "commit: $commit"
    Write-Host "result: $resultWord"
    foreach ($line in $summary) { Write-Host $line }
    Write-Host "artifacts: $baseline"
    Write-Host "====================================================="

    $summaryLines = @(
        "SnakeOS-rs baseline check",
        "time:   $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')",
        "commit: $commit",
        "result: $resultWord",
        ""
    ) + $summary
    Set-Content -Path (Join-Path $baseline "summary.txt") -Value $summaryLines -Encoding UTF8

    if ($failed) { exit 1 } else { exit 0 }
} finally {
    Pop-Location
}
