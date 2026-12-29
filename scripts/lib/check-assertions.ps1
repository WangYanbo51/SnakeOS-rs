# Report assertions for one QEMU chain. `Rep`, `RepNum` and `Add-Check`
# come from check-helpers.ps1.

function Add-ModeChecks {
    param(
        [System.Collections.ArrayList]$Checks,
        [hashtable]$Mode,
        $Rep,
        $Sum,
        [int]$ExitCode,
        [string]$Text,
        [string]$Baseline
    )
    $name = $Mode.Name
    if ($Mode.Initrd) {
        Add-InitrdChecks -Checks $Checks -Mode $Mode -Rep $Rep -Sum $Sum -ExitCode $ExitCode -Text $Text
        return
    }
    # ---- runner / boot ---------------------------------------------------
    Add-Check $checks "QEMU runner exit 0" ($ExitCode -eq 0)
    Add-Check $checks "structured report.json produced" ($null -ne $Sum)
    Add-Check $checks "kernel reached diagnostic console (report kernel.ready)" (($null -ne $Sum) -and ($Sum.ready -eq $true))
    Add-Check $checks "no panic marker" (-not ($Text -match "!!! PANIC !!!|\[kernel\] FATAL:"))
    Add-Check $checks "boot source = $($Mode.Source)" ((Rep $Rep "boot.source") -eq $Mode.Source)
    Add-Check $checks "boot ABI version 5" ((Rep $Rep "boot.abi") -eq "5")
    Add-Check $checks "boot irq_mode = $($Mode.IrqModeCode)" ((Rep $Rep "boot.irq_mode") -eq $Mode.IrqModeCode)
    Add-Check $checks "devfs: atomic input records" ((Rep $Rep "user.devices") -eq "ok")
    Add-Check $checks "ramfs: mounted at /tmp" ((Rep $Rep "fs.ramfs") -eq "ok")
    if ($Mode.DiskElf) {
        Add-Check $checks "boot: explicit disk ELF request" ((Rep $Rep "boot.post_action") -eq "3")
        Add-Check $checks "initramfs: FAT32 kept at / and initramfs attached at /initrd" `
            ((Rep $Rep "fs.root") -eq "fat32" -and (Rep $Rep "initrd.state") -eq "ok" -and (Rep $Rep "fs.initramfs") -eq "ok")
        Add-Check $checks "FAT32 ELF: loaded and exited normally" ((Rep $Rep "user.disk") -eq "ok" -and (Rep $Rep "user.disk.status") -eq "0")
        Add-Check $checks "disk process resources restored" ((Rep $Rep "proc.disk_reaped") -eq "ok")
        if ($Mode.Shell) {
            Add-Check $checks "shell: external pipeline" ($Text.Contains("[user] Hello, from my app!") -and (Rep $Rep "user.exec") -eq "ok")
            Add-Check $checks "shell: Ctrl+C and exit" ($Text.Contains("[user] interrupted") -and $Text.Contains("[user] shell exit"))
        } elseif ($Mode.Tty) {
            Add-Check $checks "devfs: translated keys echoed by stdin" ($Text -cmatch '\[user\] A[\r\n]+\[user\] b[\r\n]+')
            $source = if ($Mode.NoPs2) { "USB" } else { "PS/2" }
            Add-Check $checks "devfs: raw key source" ($Text.Contains("[user] Enter from $source"))
            Add-Check $checks "devfs: simultaneous raw events" ($Text.Contains("[user] console and raw input ok"))
        } elseif ($Mode.Stress) {
            $window = [regex]::Match($Text, '(?s)\[user\] stress begin(.*?)\[user\] stress end')
            $body = $window.Groups[1].Value
            # One baseline wait followed by 64 measured waits.
            $samples = [regex]::Matches($body, '\[report\] proc\.resources=[^\r\n]+')
            $unique = @($samples | ForEach-Object { $_.Value } | Select-Object -Unique)
            Add-Check $checks "stress: stable resource counts after every wait" `
                ($window.Success -and $samples.Count -eq 65 -and $unique.Count -eq 1)
            Add-Check $checks "stress: baseline plus 64 execs, 16 deliberate faults" `
                ([regex]::Matches($body, '\[report\] user\.exec=ok').Count -eq 65 -and
                 [regex]::Matches($body, '\[report\] proc\.fault=pid=\d+,vector=6\b').Count -eq 16)
        } else {
            Add-Check $checks "kmsg: snapshot, read fault, poll and live error record" ($Text.Contains("[user] kmsg snapshot and follow ok"))
            Add-Check $checks "threads: preemption, TLS and join" ($Text.Contains("[user] threads preemption tls join ok"))
            Add-Check $checks "threads: futex, mutex and condvar" ($Text.Contains("[user] futex mutex condvar ok"))
            $random = if ($Mode.Nvme) { "ok" } else { "unsupported" }
            Add-Check $checks "random: RDRAND $random" ($Text.Contains("[user] rdrand $random"))
            Add-Check $checks "resources: soft limits" ($Text.Contains("[user] resource limits ok"))
            Add-Check $checks "threads: shared file stress" ($Text.Contains("[user] thread file stress ok"))
            Add-Check $checks "IPC: message boundaries, blocking and hangup" ($Text.Contains("[user] channel messages and hangup ok"))
            Add-Check $checks "IPC: descriptor rollback" ($Text.Contains("[user] ipc descriptor rollback ok"))
            Add-Check $checks "IPC: Ring 3 shared memory service" ($Text.Contains("[user] ipc service shared memory ok"))
            Add-Check $checks "accounts: guest credentials and inherited rights" ($Text.Contains("[user] guest credentials ok"))
            Add-Check $checks "filesystem: inode permissions" ($Text.Contains("[user] inode permissions ok"))
            Add-Check $checks "ABI: all 65 syscalls exercised" ((Rep $Rep "syscall.disk_coverage") -eq "65")
            Add-Check $checks "ABI: metadata, time, pipe and poll" ($Text.Contains("[user] metadata and clocks ok") -and $Text.Contains("[user] pipes and poll ok"))
            Add-Check $checks "FAT32 ELF: external program wrote to stdout" ($Text.Contains("[user] Hello from FAT32 on SnakeOS!"))
            Add-Check $checks "info: process snapshots and system information" ($Text.Contains("[user] procfs and sysfs snapshots ok"))
            Add-Check $checks "devfs: standard streams, null, input and kill" ($Text.Contains("[user] devfs and interruptible stdin ok"))
            Add-Check $checks "ramfs: limits, unlink and descriptor lifetime" ($Text.Contains("[user] ramfs quotas and unlink ok"))
            Add-Check $checks "VFS: read, seek and share offset across fork/exec" ($Text.Contains("[user] VFS shared offset ok"))
            Add-Check $checks "fork: parent reaped replacement image" ($Text.Contains("[user] fork exec wait ok"))
            Add-Check $checks "SYS_EXEC: replaced from FAT32 with CLOEXEC and argc=0" `
                ((Rep $Rep "user.exec") -eq "ok" -and $Text.Contains("[user] exec errors preserved") -and $Text.Contains("[user] exec CLOEXEC ok") -and $Text.Contains("[user] exec argc0 ok"))
        }
    } else {
        Add-Check $checks "boot: disk ELF not requested" ((Rep $Rep "boot.post_action") -eq "0" -and $null -eq (Rep $Rep "user.disk"))
        Add-Check $checks "initramfs: read-only root mounted (FAT32 at /mnt, fs.initramfs=ok)" `
            ((Rep $Rep "fs.root") -eq "initramfs" -and (Rep $Rep "initrd.state") -eq "ok" -and (Rep $Rep "fs.initramfs") -eq "ok")
    }
    $ps2Code = "0"
    if ($Mode.NoPs2) { $ps2Code = "1" }
    Add-Check $checks "boot ps2_mode = $ps2Code" ((Rep $Rep "boot.ps2_mode") -eq $ps2Code)
    Add-Check $checks "kernel base/entry reported" ((Rep $Rep "boot.kernel_base") -ne $null -and (Rep $Rep "boot.kernel_entry") -ne $null)
    Add-Check $checks "initrd loaded by boot loader (< 4 GiB, <= 32 MiB)" `
        ((RepNum $Rep "initrd.size") -gt 0 -and (RepNum $Rep "initrd.size") -le 33554432 -and (RepNum $Rep "initrd.base") -gt 0 -and (RepNum $Rep "initrd.base") -lt 4294967296)
    Add-Check $checks "initrd staged into kernel memory and parsed (initrd.check=ok)" ((Rep $Rep "initrd.check") -eq "ok")

    # ---- paging / memory -------------------------------------------------
    Add-Check $checks "paging: own tables active, NX=1 WP=1, mappings" `
        ((Rep $Rep "paging.nx") -eq "1" -and (Rep $Rep "paging.wp") -eq "1" -and (RepNum $Rep "paging.mapped_2m") -gt 0 -and (RepNum $Rep "paging.table_pages") -gt 0)
    Add-Check $checks "paging: protection self-test 5/5 faults" `
        ((Rep $Rep "paging.selftest") -eq "ok" -and (Rep $Rep "paging.faults") -eq "5/5")
    Add-Check $checks "vmem: user roots isolated and reclaimed" ((Rep $Rep "vmem.user_roots") -eq "ok")
    Add-Check $checks "vmem: private anonymous pages" ((Rep $Rep "vmem.vma") -eq "ok")
    Add-Check $checks "vmem: checked user copies" ((Rep $Rep "vmem.user_copy") -eq "ok")
    Add-Check $checks "process: exit and reap" ((Rep $Rep "proc.table") -eq "ok")
    Add-Check $checks "user: ring 3 faults and retry" ((Rep $Rep "user.ring3") -eq "ok")
    Add-Check $checks "user: timer preemption" ((Rep $Rep "user.preempt") -eq "ok")
    Add-Check $checks "user: syscall and sysret" ((Rep $Rep "user.syscall") -eq "ok" -and (Rep $Rep "syscall.unknown") -eq "6")
    Add-Check $checks "user: two complete stdout writes" ((Rep $Rep "user.stdout") -eq "2")
    Add-Check $checks "process: spawn rollback, wait OOM and orphan collection" ((Rep $Rep "proc.rollback") -eq "ok")
    Add-Check $checks "user: kill interrupts wait and sleep" ((Rep $Rep "user.kill_wait") -eq "ok")
    Add-Check $checks "user: blocking wait, fault status and copyout retry" ((Rep $Rep "user.wait") -eq "ok" -and (Rep $Rep "proc.fault") -match "^pid=[0-9]+,vector=6$")
    Add-Check $checks "user: exec stack OOM rollback" ((Rep $Rep "user.exec_rollback") -eq "ok")
    Add-Check $checks "user: fork rollback and COW page ownership" ((Rep $Rep "proc.fork_rollback") -eq "ok" -and (Rep $Rep "vmem.cow") -eq "ok")
    Add-Check $checks "user: fork, shared mappings, COW and read" ((Rep $Rep "user.fork") -eq "ok")
    Add-Check $checks "user: FD sharing and cleanup" ((Rep $Rep "user.fd") -eq "ok")
    Add-Check $checks "user: full argument page and auxv" ((Rep $Rep "user.argv") -eq "ok")
    Add-Check $checks "user: Rust ELF fault isolation, stdout and exit" ((Rep $Rep "user.rust") -eq "ok")
    Add-Check $checks "paging: 2MiB split/merge round trip" ((Rep $Rep "paging.splitmerge") -eq "ok")
    Add-Check $checks "mem: allocator self-test + DMA region ok" `
        ((Rep $Rep "mem.selftest") -eq "ok" -and (Rep $Rep "mem.dma") -eq "ok")
    Add-Check $checks "mem: allocator stats reported (regions/low/high/free/max_phys)" `
        ((RepNum $Rep "mem.regions") -gt 0 -and (RepNum $Rep "mem.low_pages") -gt 0 -and (RepNum $Rep "mem.free_pages") -gt 0 -and (RepNum $Rep "mem.max_phys_end") -gt 0)
    if ($Mode.HighMem) {
        Add-Check $checks "mem: page above 4 GiB allocated/written/freed" `
            ((Rep $Rep "mem.high") -eq "1" -and (RepNum $Rep "mem.high_pages") -gt 0)
    } else {
        Add-Check $checks "mem: high-memory test skipped (no RAM above 4 GiB)" ((Rep $Rep "mem.high") -eq "0")
    }
    Add-Check $checks "vmem: self-test (double map, attributes, RO/NX, SMEP/SMAP, split/merge)" `
        ((Rep $Rep "vmem.selftest") -eq "ok" -and (Rep $Rep "vmem.attrs") -eq "ok" -and (Rep $Rep "vmem.perms") -eq "ok")
    Add-Check $checks "cpu: PAT WC, PCID (when supported), SMEP, SMAP enabled" `
        ((Rep $Rep "cpu.pat") -eq "1" -and ((Rep $Rep "cpu.pcid") -eq "0" -or (Rep $Rep "cpu.pcid") -eq "1") -and (Rep $Rep "cpu.smep") -eq "1" -and (Rep $Rep "cpu.smap") -eq "1")
    Add-Check $checks "heap: self-test ok (Box/Vec/String/align/churn/leak-free)" `
        ((Rep $Rep "heap.selftest") -eq "ok" -and (RepNum $Rep "heap.reserved_kib") -gt 0 -and (Rep $Rep "heap.live_bytes") -eq "0")
    Add-Check $checks "framebuffer mapped WC in vmem window" `
        ((Rep $Rep "vmem.fb_mem") -eq "WC" -and (RepNum $Rep "gfx.back_buffer_kib") -gt 0 -and (RepNum $Rep "video.width") -gt 0)
    Add-Check $checks "video mode + back buffer reported" `
        ((RepNum $Rep "video.height") -gt 0 -and (RepNum $Rep "video.stride") -gt 0 -and (Rep $Rep "video.format") -ne $null -and (RepNum $Rep "gfx.back_buffer_kib") -gt 0)

    Add-Check $checks "time: wall clock (RTC ok|none) + FAT timestamp encodable" `
        (((Rep $Rep "time.wall") -eq "ok" -or (Rep $Rep "time.wall") -eq "none") -and ((Rep $Rep "time.fat") -match '^0x[0-9a-f]{4}:0x[0-9a-f]{4}$'))

    Add-Check $checks "log: static ring captures boot log (replay matches, 32 KiB)" `
        ((Rep $Rep "log.ring") -eq "ok" -and (RepNum $Rep "log.ring.bytes") -gt 0 -and (RepNum $Rep "log.ring.capacity") -eq 32768 -and (RepNum $Rep "log.ring.lost") -ge 0)

    # ---- threads ---------------------------------------------------------
    Add-Check $checks "thread: scheduler ready (boot + idle, guard pages)" ((Rep $Rep "thread.ready") -eq "1")
    Add-Check $checks "thread: context switch self-test" ((Rep $Rep "thread.context") -eq "ok" -and (Rep $Rep "thread.selftest") -eq "ok")
    Add-Check $checks "thread: tick preemption + FPU/SSE state + sleep/wake" `
        ((Rep $Rep "thread.preempt") -eq "ok" -and (Rep $Rep "thread.fpu") -eq "ok" -and (Rep $Rep "thread.sleep") -eq "ok")
    Add-Check $checks "thread: preemptive scheduler active" ((Rep $Rep "thread.sched") -eq "ok")
    Add-Check $checks "thread: stack guard page + unmapped on join" ((Rep $Rep "thread.guard") -eq "ok")
    Add-Check $checks "thread: detach auto-reclaim" ((Rep $Rep "thread.detach") -eq "ok")
    Add-Check $checks "thread: tid churn + stack slot reuse" ((Rep $Rep "thread.churn") -eq "ok")
    Add-Check $checks "thread: mixed preemption stress / leak-free" ((Rep $Rep "thread.stress") -eq "ok")

    # ---- synchronization -------------------------------------------------
    foreach ($k in @("spinlock", "mutex", "semaphore", "completion", "misuse")) {
        Add-Check $checks "sync: $k self-test" ((Rep $Rep "sync.$k") -eq "ok")
    }
    Add-Check $checks "sync: selftest completed" ((Rep $Rep "sync.selftest") -eq "ok")

    # ---- PCI / device model / DMA ---------------------------------------
    Add-Check $checks "pci: ECAM access selected from MCFG" ((Rep $Rep "pci.access") -eq "ecam" -and (RepNum $Rep "pci.ecam_segments") -gt 0)
    Add-Check $checks "pci: devices enumerated (MSI/MSI-X counts)" `
        ((RepNum $Rep "pci.devices") -gt 0 -and (Rep $Rep "pci.msi") -ne $null -and (Rep $Rep "pci.msix") -ne $null)
    Add-Check $checks "pci: config self-test (ECAM vs legacy, BAR/cap sane)" ((Rep $Rep "pci.selftest") -eq "ok")
    Add-Check $checks "device: model ready (MMIO/IO resources distributed)" `
        ((RepNum $Rep "device.total") -gt 0 -and (RepNum $Rep "device.mmio") -gt 0 -and (RepNum $Rep "device.bound") -ge 1)
    Add-Check $checks "device: model self-test (match/probe/timeout/BAR/vector contract)" ((Rep $Rep "device.selftest") -eq "ok")
    Add-Check $checks "dma: buffer self-test" ((Rep $Rep "dma.buffer") -eq "ok")
    Add-Check $checks "dma: edu DMA round-trip" ((Rep $Rep "dma.edu") -eq "ok")

    # ---- block layer / NVMe (stage 6a) ----------------------------------
    Add-Check $checks "block: abstraction self-test (mock disk, bounds, registry)" `
        ((Rep $Rep "block.selftest") -eq "ok")
    Add-Check $checks "partition: MBR/GPT parser + CRC32 + slice self-test" `
        ((Rep $Rep "partition.mbr") -eq "ok" -and (Rep $Rep "partition.gpt") -eq "ok" -and (Rep $Rep "partition.slice") -eq "ok" -and (Rep $Rep "partition.selftest") -eq "ok")
    Add-Check $checks "cache: block cache self-test (hit/LRU writeback/flush/bounds)" `
        ((Rep $Rep "cache.hit") -eq "ok" -and (Rep $Rep "cache.lru") -eq "ok" -and (Rep $Rep "cache.flush") -eq "ok" -and (Rep $Rep "cache.bounds") -eq "ok" -and (Rep $Rep "cache.selftest") -eq "ok")
    Add-Check $checks "vfs: path/mount/io/dir + MBR/GPT partition-cache chain self-test" `
        ((Rep $Rep "vfs.path") -eq "ok" -and (Rep $Rep "vfs.mount") -eq "ok" -and (Rep $Rep "vfs.io") -eq "ok" -and (Rep $Rep "vfs.dir") -eq "ok" -and (Rep $Rep "vfs.partition") -eq "ok" -and (Rep $Rep "vfs.selftest") -eq "ok")
    Add-Check $checks "fat32: BPB/FSInfo/chain/IO/dir/VFS self-test on in-memory volume" `
        ((Rep $Rep "fs.bpb") -eq "ok" -and (Rep $Rep "fs.chain") -eq "ok" -and (Rep $Rep "fs.io") -eq "ok" -and (Rep $Rep "fs.dir") -eq "ok" -and (Rep $Rep "fs.lfn") -eq "ok" -and (Rep $Rep "fs.vfs") -eq "ok" -and (Rep $Rep "fs.selftest") -eq "ok")
    Add-Check $checks "fs: runtime write policy = read-write (selftest+disk-write build; production build is read-only)" `
        ((Rep $Rep "fs.runtime.mode") -eq "read-write")
    if (-not $Mode.Nvme -and -not $Mode.Sata -and -not $Mode.HddIso) {
        Add-Check $checks "partition: no data disk attached -> 0 devices, scheme none" `
            ((Rep $Rep "partition.devices") -eq "0" -and (Rep $Rep "partition.scheme") -eq "none" -and (Rep $Rep "partition.count") -eq "0")
    }
    if ($Mode.Nvme) {
        Add-Check $checks "nvme: controller present, identify ok, version/serial/model reported" `
            ((Rep $Rep "nvme.present") -eq "1" -and (Rep $Rep "nvme.identify") -eq "ok" -and (Rep $Rep "nvme.version") -ne $null -and (Rep $Rep "nvme.serial") -ne $null -and (Rep $Rep "nvme.model") -ne $null)
        Add-Check $checks "nvme: namespace geometry (namespaces >= 1, nsze > 0, lba 512 B, io depth >= 2)" `
            ((RepNum $Rep "nvme.namespaces") -ge 1 -and (RepNum $Rep "nvme.nsze") -gt 0 -and (Rep $Rep "nvme.lba_size") -eq "512" -and (RepNum $Rep "nvme.io_depth") -ge 2)
        Add-Check $checks "nvme: read/write/flush round-trip self-test (sector restored)" `
            ((Rep $Rep "nvme.read") -eq "ok" -and (Rep $Rep "nvme.write") -eq "ok" -and (Rep $Rep "nvme.flush") -eq "ok" -and (Rep $Rep "nvme.selftest") -eq "ok")
        Add-Check $checks "nvme: completions interrupt-driven (MSI-X/MSI on APIC backend)" `
            ((Rep $Rep "nvme.irq") -eq "msi")
        Add-Check $checks "partition: GPT basic-data partition found on NVMe disk (SNAKEOS, LBA 2048, 30687 blocks)" `
            ((Rep $Rep "partition.devices") -eq "1" -and (Rep $Rep "partition.scheme") -eq "gpt" -and (Rep $Rep "partition.count") -eq "1" -and (Rep $Rep "partition.first.type") -eq "basic-data" -and (Rep $Rep "partition.first.start") -eq "2048" -and (Rep $Rep "partition.first.blocks") -eq "30687" -and (Rep $Rep "partition.first.name") -eq "SNAKEOS")
        Add-Check $checks "fs: FAT32 volume mounted on NVMe GPT partition (label SNAKEOS-RS, 30183 clusters x 512 B, HELLO.TXT + DOCS/README.TXT)" `
            ((Rep $Rep "fs.present") -eq "1" -and (Rep $Rep "fs.volume") -eq "fat32" -and (Rep $Rep "fs.label") -eq "SNAKEOS-RS" -and (Rep $Rep "fs.cluster_bytes") -eq "512" -and (Rep $Rep "fs.clusters") -eq "30183" -and (Rep $Rep "fs.readdir") -eq "ok" -and (Rep $Rep "fs.hello") -eq "ok" -and (Rep $Rep "fs.subdir") -eq "ok")
        Add-Check $checks "fs: multi-cluster write/truncate/unlink + mkdir on NVMe disk" `
            ((Rep $Rep "fs.write") -eq "ok" -and (Rep $Rep "fs.mkdir") -eq "ok")
        Add-Check $checks "fs: persistence marker on NVMe disk (created on first boot, ok after remount)" `
            (@("created", "ok") -contains (Rep $Rep "fs.persist"))
        Add-Check $checks "fs: runtime volume mounted on NVMe (fs.runtime=mounted, nvme0, SNAKEOS-RS, 30183 clusters)" `
            ((Rep $Rep "fs.runtime") -eq "mounted" -and (Rep $Rep "fs.runtime.device") -eq "nvme0" -and (Rep $Rep "fs.runtime.label") -eq "SNAKEOS-RS" -and (Rep $Rep "fs.runtime.clusters") -eq "30183")
        Add-Check $checks "fs: runtime API self-test ok (read_file HELLO.TXT, write/read/stat/list/unlink API.TXT)" `
            ((Rep $Rep "fs.api") -eq "ok")
    } else {
        Add-Check $checks "nvme: no controller attached -> skipped (present=0, identify=skipped)" `
            ((Rep $Rep "nvme.present") -eq "0" -and (Rep $Rep "nvme.identify") -eq "skipped")
    }

    # ---- AHCI / SATA (stage 6b) -----------------------------------------
    if ($Mode.Sata) {
        Add-Check $checks "ahci: controller + SATA disk present, identify ok, version/model reported" `
            ((Rep $Rep "ahci.present") -eq "1" -and (Rep $Rep "ahci.identify") -eq "ok" -and (Rep $Rep "ahci.type") -eq "sata" -and (Rep $Rep "ahci.version") -ne $null -and (Rep $Rep "ahci.model") -ne $null)
        Add-Check $checks "ahci: geometry (port >= 0, sectors > 0, lba 512 B)" `
            ((RepNum $Rep "ahci.port") -ge 0 -and (RepNum $Rep "ahci.sectors") -gt 0 -and (Rep $Rep "ahci.lba_size") -eq "512")
        Add-Check $checks "ahci: read/write/flush round-trip self-test (sector restored)" `
            ((Rep $Rep "ahci.read") -eq "ok" -and (Rep $Rep "ahci.write") -eq "ok" -and (Rep $Rep "ahci.flush") -eq "ok" -and (Rep $Rep "ahci.selftest") -eq "ok")
        Add-Check $checks "ahci: completions interrupt-driven (MSI on APIC backend)" `
            ((Rep $Rep "ahci.irq") -eq "msi")
        Add-Check $checks "partition: MBR FAT32 partition found on SATA disk (type 0x0C, LBA 2048, 30720 blocks)" `
            ((Rep $Rep "partition.devices") -eq "1" -and (Rep $Rep "partition.scheme") -eq "mbr" -and (Rep $Rep "partition.count") -eq "1" -and (Rep $Rep "partition.first.type") -eq "fat32" -and (Rep $Rep "partition.first.start") -eq "2048" -and (Rep $Rep "partition.first.blocks") -eq "30720" -and (Rep $Rep "partition.first.name") -eq "-")
        Add-Check $checks "fs: FAT32 volume mounted on SATA MBR partition (label SNAKEOS-RS, 30214 clusters x 512 B, HELLO.TXT + DOCS/README.TXT)" `
            ((Rep $Rep "fs.present") -eq "1" -and (Rep $Rep "fs.volume") -eq "fat32" -and (Rep $Rep "fs.label") -eq "SNAKEOS-RS" -and (Rep $Rep "fs.cluster_bytes") -eq "512" -and (Rep $Rep "fs.clusters") -eq "30214" -and (Rep $Rep "fs.readdir") -eq "ok" -and (Rep $Rep "fs.hello") -eq "ok" -and (Rep $Rep "fs.subdir") -eq "ok")
        Add-Check $checks "fs: multi-cluster write/truncate/unlink + mkdir on SATA disk" `
            ((Rep $Rep "fs.write") -eq "ok" -and (Rep $Rep "fs.mkdir") -eq "ok")
        Add-Check $checks "fs: persistence marker on SATA disk (created on first boot, ok after remount)" `
            (@("created", "ok") -contains (Rep $Rep "fs.persist"))
        Add-Check $checks "fs: runtime volume mounted on SATA (fs.runtime=mounted, ahci0, SNAKEOS-RS, 30214 clusters)" `
            ((Rep $Rep "fs.runtime") -eq "mounted" -and (Rep $Rep "fs.runtime.device") -eq "ahci0" -and (Rep $Rep "fs.runtime.label") -eq "SNAKEOS-RS" -and (Rep $Rep "fs.runtime.clusters") -eq "30214")
        Add-Check $checks "fs: runtime API self-test ok (read_file HELLO.TXT, write/read/stat/list/unlink API.TXT)" `
            ((Rep $Rep "fs.api") -eq "ok")
    } elseif ($Mode.HddIso) {
        Add-Check $checks "ahci: hybrid ISO boot disk present, identify + read/write/flush selftest ok" `
            ((Rep $Rep "ahci.present") -eq "1" -and (Rep $Rep "ahci.identify") -eq "ok" -and (Rep $Rep "ahci.type") -eq "sata" -and (RepNum $Rep "ahci.sectors") -gt 0 -and (Rep $Rep "ahci.lba_size") -eq "512" -and (Rep $Rep "ahci.read") -eq "ok" -and (Rep $Rep "ahci.write") -eq "ok" -and (Rep $Rep "ahci.flush") -eq "ok" -and (Rep $Rep "ahci.selftest") -eq "ok")
        $wantAhciIrq = if ((Rep $Rep "irq.backend") -eq "apic") { "msi" } else { "poll" }
        Add-Check $checks "ahci: completion path follows the interrupt backend ($wantAhciIrq)" `
            ((Rep $Rep "ahci.irq") -eq $wantAhciIrq)
        Add-Check $checks "partition: hybrid ISO disk has GPT with the EFI System Partition (2880 blocks)" `
            ((Rep $Rep "partition.devices") -eq "1" -and (Rep $Rep "partition.scheme") -eq "gpt" -and (Rep $Rep "partition.count") -eq "1" -and (Rep $Rep "partition.first.type") -eq "other" -and (RepNum $Rep "partition.first.start") -gt 0 -and (RepNum $Rep "partition.first.blocks") -eq 2880 -and (Rep $Rep "partition.first.name") -eq "EFI System")
    } else {
        Add-Check $checks "ahci: no SATA disk attached -> skipped (present=0, identify=skipped)" `
            ((Rep $Rep "ahci.present") -eq "0" -and (Rep $Rep "ahci.identify") -eq "skipped")
    }
    if (-not $Mode.Nvme -and -not $Mode.Sata) {
        Add-Check $checks "fs: no FAT32 data volume on the boot medium -> skipped (present=0)" `
            ((Rep $Rep "fs.present") -eq "0" -and (Rep $Rep "fs.volume") -eq "none" -and (Rep $Rep "fs.label") -eq "-" -and (Rep $Rep "fs.cluster_bytes") -eq "0" -and (Rep $Rep "fs.clusters") -eq "0" -and (Rep $Rep "fs.readdir") -eq "skipped" -and (Rep $Rep "fs.hello") -eq "skipped" -and (Rep $Rep "fs.subdir") -eq "skipped" -and (Rep $Rep "fs.write") -eq "skipped" -and (Rep $Rep "fs.mkdir") -eq "skipped" -and (Rep $Rep "fs.persist") -eq "skipped")
        Add-Check $checks "fs: runtime volume not mounted (fs.runtime=none, fs.api=skipped)" `
            ((Rep $Rep "fs.runtime") -eq "none" -and (Rep $Rep "fs.runtime.device") -eq "-" -and (Rep $Rep "fs.runtime.label") -eq "-" -and (Rep $Rep "fs.runtime.clusters") -eq "0" -and (Rep $Rep "fs.api") -eq "skipped")
    }

    # ---- ACPI ------------------------------------------------------------
    Add-Check $checks "acpi: RSDP -> XSDT/RSDT parsed, APIC MMIO mapped" `
        ((Rep $Rep "acpi.present") -eq "1" -and ((Rep $Rep "acpi.sdt") -eq "xsdt" -or (Rep $Rep "acpi.sdt") -eq "rsdt") -and (RepNum $Rep "acpi.tables") -gt 0 -and (RepNum $Rep "acpi.parsed") -gt 0 -and (Rep $Rep "acpi.apic_mmio_ready") -eq "1")
    Add-Check $checks "acpi: MADT LAPIC + IOAPIC + ISO tables" `
        ((Rep $Rep "acpi.madt") -eq "1" -and (RepNum $Rep "acpi.cpus") -gt 0 -and (RepNum $Rep "acpi.ioapics") -gt 0 -and (RepNum $Rep "acpi.iso_count") -gt 0)
    Add-Check $checks "acpi: MADT ISO ISA0 -> GSI2" `
        ((Rep $Rep "acpi.iso_isa0_gsi") -eq "2" -and (Rep $Rep "acpi.iso_isa0_flags") -eq "0x0")
    Add-Check $checks "acpi: FADT poweroff/PM timer/reset/_S5" `
        ((Rep $Rep "acpi.fadt") -eq "1" -and (RepNum $Rep "acpi.pm1a_cnt") -gt 0 -and (RepNum $Rep "acpi.pm_tmr") -gt 0 -and (RepNum $Rep "acpi.reset_reg") -gt 0)
    Add-Check $checks "acpi: MCFG ECAM segments" ((Rep $Rep "acpi.mcfg") -eq "1" -and (RepNum $Rep "acpi.mcfg_segments") -gt 0)
    Add-Check $checks "acpi: HPET registered + counter running" `
        ((Rep $Rep "acpi.hpet") -eq "1" -and (Rep $Rep "acpi.hpet_ready") -eq "1" -and (RepNum $Rep "acpi.hpet_period_ns") -gt 0 -and (RepNum $Rep "acpi.hpet_timers") -gt 0)
    Add-Check $checks "acpi: selftest ok" ((Rep $Rep "acpi.selftest") -eq "ok")

    # ---- interrupt / timer backend --------------------------------------
    if ($Mode.Backend -eq "legacy") {
        $expectedHint = "legacy"
        Add-Check $checks "irq: hint legacy -> PIC/PIT backend" `
            ((Rep $Rep "irq.mode") -eq $expectedHint -and (Rep $Rep "irq.backend") -eq "pic" -and (Rep $Rep "irq.pic_remap") -eq "1" -and (Rep $Rep "irq.pit_hz") -eq "1000")
        Add-Check $checks "irq: APIC never initialised on legacy backend" `
            ((Rep $Rep "irq.x2apic") -eq $null -and (Rep $Rep "irq.timer_counts_per_ms") -eq $null)
        Add-Check $checks "irq: MSI skipped on legacy PIC backend" ((Rep $Rep "irq.msi") -eq "skipped")
    } else {
        $expectedHint = if ($Mode.Hint) { $Mode.Hint } else { "auto" }
        $x2 = if ($Mode.X2Apic) { "1" } else { "0" }
        Add-Check $checks "irq: hint $expectedHint -> APIC backend, x2apic=$x2" `
            ((Rep $Rep "irq.mode") -eq $expectedHint -and (Rep $Rep "irq.backend") -eq "apic" -and (Rep $Rep "irq.x2apic") -eq $x2)
        Add-Check $checks "irq: LAPIC/IOAPIC mapped, spurious vector 47" `
            ((Rep $Rep "irq.lapic_base") -eq "0xfee00000" -and (RepNum $Rep "irq.ioapic_entries") -gt 0 -and (Rep $Rep "irq.spurious_vec") -eq "47")
        if ($Mode.NoPs2) {
            Add-Check $checks "irq: PS/2 lines not routed (gsi_kbd/gsi_mouse absent)" `
                ($null -eq (Rep $Rep "irq.gsi_kbd") -and $null -eq (Rep $Rep "irq.gsi_mouse"))
        } else {
            Add-Check $checks "irq: keyboard GSI1, mouse GSI12" `
                ((Rep $Rep "irq.gsi_kbd") -eq "1" -and (Rep $Rep "irq.gsi_mouse") -eq "12")
        }
        Add-Check $checks "irq: timer calibrated from HPET/PM timer at 1000 Hz" `
            ((RepNum $Rep "irq.timer_counts_per_ms") -gt 0 -and (Rep $Rep "irq.timer_hz") -eq "1000" -and ((Rep $Rep "irq.timer_source") -eq "HPET" -or (Rep $Rep "irq.timer_source") -eq "PM timer"))
        Add-Check $checks "irq: MSI delivery via edu (vector 48, 2 interrupts)" `
            ((Rep $Rep "irq.msi") -eq "ok" -and (Rep $Rep "irq.msi_hits") -eq "2")
        $hasMsix = (RepNum $Rep "pci.msix") -gt 0
        $msixOk = if ($hasMsix) { (Rep $Rep "irq.msix") -eq "table_ok" -or (Rep $Rep "irq.msix") -eq "skipped_bound" } else { (Rep $Rep "irq.msix") -eq "no_device" }
        Add-Check $checks "irq: MSI-X table programmed/restored (or skipped when no unbound MSI-X device)" $msixOk
    }
    Add-Check $checks "irq: vector pool ownership self-test" ((Rep $Rep "irq.selftest") -eq "ok" -and (Rep $Rep "irq.vector_base") -eq "48" -and (Rep $Rep "irq.vector_count") -eq "16")

    # ---- xHCI (stage 5b / 5d helpers) -----------------------------------
    Add-Check $checks "xhci: controller present, reset/running, No-Op ok, protocol helpers ok" `
        ((Rep $Rep "xhci.present") -eq "1" -and (Rep $Rep "xhci.reset") -eq "ok" -and (Rep $Rep "xhci.state") -eq "running" -and (Rep $Rep "xhci.noop") -eq "ok" -and (Rep $Rep "xhci.selftest") -eq "ok" -and (Rep $Rep "xhci.ep_selftest") -eq "ok")
    Add-Check $checks "xhci: capability registers sane (slots/ports/intrs/ctx)" `
        ((Rep $Rep "xhci.controllers") -eq "1" -and (RepNum $Rep "xhci.slots") -gt 0 -and (RepNum $Rep "xhci.ports") -gt 0 -and (RepNum $Rep "xhci.intrs") -gt 0 -and ((Rep $Rep "xhci.ctx_size") -eq "32" -or (Rep $Rep "xhci.ctx_size") -eq "64") -and (Rep $Rep "xhci.version") -ne $null)
    if ($Mode.Backend -eq "legacy") {
        Add-Check $checks "xhci: polled mode on legacy PIC backend (no MSI/MSI-X)" `
            ((Rep $Rep "xhci.irq") -eq "poll" -and (RepNum $Rep "xhci.irq_hits") -eq 0)
        Add-Check $checks "xhci: firmware handover + scratchpad count reported" `
            ($null -ne (Rep $Rep "xhci.legacy") -and (RepNum $Rep "xhci.scratchpads") -eq 0)
    } else {
        Add-Check $checks "xhci: MSI-X/MSI vector delivered (vector in 48..63, irq hits > 0)" `
            (((Rep $Rep "xhci.irq") -eq "msix" -or (Rep $Rep "xhci.irq") -eq "msi") -and (RepNum $Rep "xhci.vector") -ge 48 -and (RepNum $Rep "xhci.vector") -le 63 -and (RepNum $Rep "xhci.irq_hits") -gt 0)
    }
    if ($Mode.Usb -eq "both") {
        Add-Check $checks "xhci: 2 USB ports connected, keyboard + mouse enumerated" `
            ((RepNum $Rep "xhci.connected") -eq 2 -and (Rep $Rep "usb.devices") -eq "2" -and (Rep $Rep "usb.hid") -eq "2" -and (Rep $Rep "usb.kbd") -eq "1" -and (Rep $Rep "usb.mouse") -eq "1")
        Add-Check $checks "usb: HID boot keyboard + mouse endpoints configured (16 TRBs each)" `
            ((Rep $Rep "usb.kbd_ep") -eq "0x81" -and (Rep $Rep "usb.kbd_mps") -eq "8" -and (Rep $Rep "usb.mouse_ep") -eq "0x81" -and (Rep $Rep "usb.mouse_mps") -eq "4" -and (Rep $Rep "usb.configured") -eq "2" -and (Rep $Rep "usb.kbd_ready") -eq "1" -and (Rep $Rep "usb.mouse_ready") -eq "1" -and (RepNum $Rep "usb.ep_trbs") -eq 32)
    } elseif ($Mode.Usb -eq "hub") {
        Add-Check $checks "xhci: 2 USB ports connected, hub + mouse behind hub + keyboard enumerated" `
            ((RepNum $Rep "xhci.connected") -eq 2 -and (Rep $Rep "usb.devices") -eq "3" -and (Rep $Rep "usb.hid") -eq "2" -and (Rep $Rep "usb.kbd") -eq "1" -and (Rep $Rep "usb.mouse") -eq "1")
        Add-Check $checks "usb: mouse behind hub + keyboard HID endpoints configured (16 TRBs each)" `
            ((Rep $Rep "usb.kbd_ep") -eq "0x81" -and (Rep $Rep "usb.kbd_mps") -eq "8" -and (Rep $Rep "usb.mouse_ep") -eq "0x81" -and (Rep $Rep "usb.mouse_mps") -eq "4" -and (Rep $Rep "usb.configured") -eq "2" -and (Rep $Rep "usb.kbd_ready") -eq "1" -and (Rep $Rep "usb.mouse_ready") -eq "1" -and (RepNum $Rep "usb.ep_trbs") -eq 32)
    } elseif ($Mode.Usb -eq "storage") {
        Add-Check $checks "xhci: 1 USB port connected, mass-storage device enumerated (no HID interfaces)" `
            ((RepNum $Rep "xhci.connected") -eq 1 -and (Rep $Rep "usb.devices") -eq "1" -and (Rep $Rep "usb.hid") -eq "0" -and (Rep $Rep "usb.kbd") -eq "0" -and (Rep $Rep "usb.mouse") -eq "0" -and (Rep $Rep "usb.configured") -eq "0" -and (RepNum $Rep "usb.ep_trbs") -eq 0)
    } else {
        Add-Check $checks "xhci: no USB device attached -> 0 connected ports" ((Rep $Rep "xhci.connected") -eq "0")
        Add-Check $checks "usb: no USB devices attached -> 0 enumerated, 0 HID interfaces, 0 endpoints configured" `
            ((Rep $Rep "usb.devices") -eq "0" -and (Rep $Rep "usb.hid") -eq "0" -and (Rep $Rep "usb.kbd") -eq "0" -and (Rep $Rep "usb.mouse") -eq "0" -and (RepNum $Rep "usb.kbd_ep") -eq 0 -and (RepNum $Rep "usb.mouse_ep") -eq 0 -and (Rep $Rep "usb.configured") -eq "0" -and (Rep $Rep "usb.kbd_ready") -eq "0" -and (Rep $Rep "usb.mouse_ready") -eq "0" -and (RepNum $Rep "usb.ep_trbs") -eq 0)
    }

    # ---- input / timer / keys -------------------------------------------
    if ($Mode.NoPs2) {
        Add-Check $checks "input: PS/2 skipped by boot config (ps2_irq=0, ps2_mouse=0, ps2_kbd=0)" `
            ((Rep $Rep "input.ps2_irq") -eq "0" -and (Rep $Rep "input.ps2_mouse") -eq "0" -and (Rep $Rep "input.ps2_kbd") -eq "0")
    } else {
        Add-Check $checks "input: PS/2 keyboard on IRQ1 (scan-enable ack) and PS/2 mouse on IRQ12 initialised" `
            ((Rep $Rep "input.ps2_irq") -eq "1" -and (Rep $Rep "input.ps2_mouse") -eq "1" -and (Rep $Rep "input.ps2_kbd") -eq "1")
    }
    Add-Check $checks "input: event queue self-test (FIFO/capacity/sources)" `
        ((Rep $Rep "input.selftest") -eq "ok" -and (Rep $Rep "input.queue_capacity") -eq "63")
    Add-Check $checks "input: USB HID boot report decoders self-test (kbd diff, mouse deltas, generic pointer)" `
        ((Rep $Rep "input.hid") -eq "ok")
    Add-Check $checks "timer: ticks alive (report timer.alive > 0)" ((RepNum $Rep "timer.alive") -gt 0)

    $events = @()
    if ($null -ne $Sum -and $null -ne $Sum.key_events) { $events = @($Sum.key_events) }
    $downKeys = @($events | Where-Object { $_.state -eq "down" } | ForEach-Object { $_.key })
    $upKeys = @($events | Where-Object { $_.state -eq "up" } | ForEach-Object { $_.key })
    foreach ($k in @("Left", "Up", "Down", "Right")) {
        Add-Check $checks "input: key press '$k' decoded" ($downKeys -contains $k)
        Add-Check $checks "input: key release '$k' decoded" ($upKeys -contains $k)
    }
    $expectedInput = "ps2"
    if ($Mode.NoPs2) { $expectedInput = "usb" }
    Add-Check $checks "input: all key events tagged source $expectedInput" `
        (($events.Count -gt 0) -and (@($events | Where-Object { $_.source -ne $expectedInput }).Count -eq 0))

    $mdiffVal = 0
    if ($Mode.Mouse) {
        $mevents = @()
        if ($null -ne $Sum -and $null -ne $Sum.mouse_events) { $mevents = @($Sum.mouse_events) }
        $moved = @($mevents | Where-Object { $_.dx -ne 0 -or $_.dy -ne 0 })
        $clicked = @($mevents | Where-Object { $_.buttons -ne "0x0" })
        Add-Check $checks "input: mouse motion events decoded ($($moved.Count))" ($moved.Count -gt 0)
        Add-Check $checks "input: mouse button press decoded ($($clicked.Count))" ($clicked.Count -gt 0)
        $expectedMouseSource = "ps2"
        if ($Mode.NoPs2) { $expectedMouseSource = "usb" }
        Add-Check $checks "input: all mouse events tagged source $expectedMouseSource" `
            (($mevents.Count -gt 0) -and (@($mevents | Where-Object { $_.source -ne $expectedMouseSource }).Count -eq 0))
        if ($null -ne $Sum -and $null -ne $Sum.mouse_diff) { $mdiffVal = [int]$Sum.mouse_diff }
        Add-Check $checks "screen changed after mouse input (pixels > 30, got $mdiffVal)" ($mdiffVal -gt 30)
        Add-Check $checks "screen-3 PNG saved" (Test-Path (Join-Path $Baseline "$name-screen-3.png"))
    }

    $diffVal = 0
    if ($null -ne $Sum -and $null -ne $Sum.screen_diff) { $diffVal = [int]$Sum.screen_diff }
    Add-Check $checks "frame changed (pixels > 500, got $diffVal)" ($diffVal -gt 500)
    Add-Check $checks "screen-1/2 PNG saved" `
        ((Test-Path (Join-Path $Baseline "$name-screen-1.png")) -and (Test-Path (Join-Path $Baseline "$name-screen-2.png")))
}

function Add-InitrdChecks {
    param(
        [System.Collections.ArrayList]$Checks,
        [hashtable]$Mode,
        $Rep,
        $Sum,
        [int]$ExitCode,
        [string]$Text
    )
    $name = $Mode.Name
    Add-Check $Checks "QEMU runner exit 0" ($ExitCode -eq 0)
    Add-Check $Checks "structured report.json produced" ($null -ne $Sum)
    Add-Check $Checks "no panic marker" (-not ($Text -match "!!! PANIC !!!|\[kernel\] FATAL:"))
    Add-Check $Checks "boot source = $($Mode.Source)" ((Rep $Rep "boot.source") -eq $Mode.Source)
    Add-Check $Checks "boot ABI version 5" ((Rep $Rep "boot.abi") -eq "5")
    Add-Check $Checks "boot.post_action = 5 (initrd PID 1 action)" ((Rep $Rep "boot.post_action") -eq "5")
    $ps2Mode = if ($Mode.RunArgs -contains "--no-ps2") { "1" } else { "0" }
    Add-Check $Checks "boot ps2_mode = $ps2Mode" ((Rep $Rep "boot.ps2_mode") -eq $ps2Mode)
    $expectedBackend = if ($Mode.Backend -eq "legacy") { "pic" } else { "apic" }
    Add-Check $Checks "irq backend = $expectedBackend" ((Rep $Rep "irq.backend") -eq $expectedBackend)
    Add-Check $Checks "core kernel self-tests passed" `
        ((Rep $Rep "paging.selftest") -eq "ok" -and (Rep $Rep "heap.selftest") -eq "ok" -and
         (Rep $Rep "thread.selftest") -eq "ok" -and (Rep $Rep "proc.table") -eq "ok")
    Add-Check $Checks "ramfs: mounted at /tmp" ((Rep $Rep "fs.ramfs") -eq "ok")
    Add-Check $Checks "devfs: atomic input records" ((Rep $Rep "user.devices") -eq "ok")

    if ($Mode.InitrdCase) {
        Add-Check $Checks "recovery: runner reached and entered console fallback" (($null -ne $Sum) -and ($Sum.ready -eq $true))
        Add-Check $Checks "recovery: kernel.ready=1 and boot.recovery=console" `
            ((Rep $Rep "kernel.ready") -eq "1" -and (Rep $Rep "boot.recovery") -eq "console")
        Add-Check $Checks "recovery: initrd.pid1=failed" ((Rep $Rep "initrd.pid1") -eq "failed")
        if ($Mode.InitrdCase -in @("no-shell", "shell-fault")) {
            Add-Check $Checks "recovery: bounded retries, PID 1 exited and reaped" (
                (Rep $Rep "user.init.status") -eq "125" -and (Rep $Rep "proc.init_reaped") -eq "ok" -and
                [regex]::Matches($Text, '\[user\] init: abnormal shell exit').Count -eq 5 -and
                $Text.Contains("[user] init: shell failure limit reached"))
            if ($Mode.InitrdCase -eq "shell-fault") {
                Add-Check $Checks "recovery: shell actually faulted" ($Text.Contains("vector=6") -and -not $Text.Contains("init: exec /BIN/SH.ELF failed"))
            }
        } else {
            Add-Check $Checks "recovery: init never reported exit" ($null -eq (Rep $Rep "user.init.status"))
        }
        Add-Check $Checks "recovery: no ACPI poweroff claimed" ($null -eq (Rep $Rep "acpi.action"))
        switch ($Mode.InitrdCase) {
            { $_ -in @("missing", "two-media", "read-error") } {
                Add-Check $Checks "initrd missing: initrd.state=missing, base/size zero" `
                    ((Rep $Rep "initrd.state") -eq "missing" -and (RepNum $Rep "initrd.size") -eq 0 -and (Rep $Rep "initrd.base") -eq "0x0" -and (Rep $Rep "initrd.check") -eq "missing")
                Add-Check $Checks "fallback root: fs.root=empty (no FAT32 data disk), fs.initramfs=absent" `
                    ((Rep $Rep "fs.root") -eq "empty" -and (Rep $Rep "fs.initramfs") -eq "absent")
            }
            "corrupt" {
                Add-Check $Checks "initrd corrupt: initrd.state=corrupt, bytes were loaded (< 4 GiB)" `
                    ((Rep $Rep "initrd.state") -eq "corrupt" -and (RepNum $Rep "initrd.size") -gt 0 -and
                     (RepNum $Rep "initrd.base") -gt 0 -and (RepNum $Rep "initrd.base") -lt 4294967296 -and (Rep $Rep "initrd.check") -eq "parse-bad-magic")
                Add-Check $Checks "fallback root: fs.root=empty (no FAT32 data disk), fs.initramfs=absent" `
                    ((Rep $Rep "fs.root") -eq "empty" -and (Rep $Rep "fs.initramfs") -eq "absent")
            }
            "no-init" {
                Add-Check $Checks "initramfs valid without /init: initrd.state=ok, fs.root=initramfs, fs.initramfs=ok" `
                    ((Rep $Rep "initrd.state") -eq "ok" -and (Rep $Rep "fs.root") -eq "initramfs" -and (Rep $Rep "fs.initramfs") -eq "ok")
            }
        }
        return
    }

    # Positive shell verification chains (`initrd-uefi` / `initrd-bios`).
    Add-Check $Checks "initrd loaded below 4 GiB (<= 32 MiB)" `
        ((RepNum $Rep "initrd.size") -gt 0 -and (RepNum $Rep "initrd.size") -le 33554432 -and
         (RepNum $Rep "initrd.base") -gt 0 -and (RepNum $Rep "initrd.base") -lt 4294967296)
    Add-Check $Checks "initramfs mounted as /, initrd.state=ok, fs.root=initramfs, fs.initramfs=ok" `
        ((Rep $Rep "initrd.state") -eq "ok" -and (Rep $Rep "fs.root") -eq "initramfs" -and (Rep $Rep "fs.initramfs") -eq "ok" -and (Rep $Rep "initrd.check") -eq "ok")
    Add-Check $Checks "resident PID 1 verify ok and init exited 0" `
        ((Rep $Rep "initrd.pid1") -eq "ok" -and (Rep $Rep "user.init.status") -eq "0" -and (Rep $Rep "proc.init_reaped") -eq "ok")
    Add-Check $Checks "QEMU powered off via ACPI after verify (exit 0, runner flag set)" `
        ((Rep $Rep "acpi.action") -eq "poweroff" -and $null -ne $Sum -and $Sum.qemu_exit -eq 0 -and $Sum.initrd_shell -eq $true)
    Add-Check $Checks "shell: cat /HELLO.TXT read initramfs root file" ($Text.Contains("[user] Hello from initramfs root!"))
    Add-Check $Checks "shell: myapp|cat pipeline executed from /BIN" ($Text.Contains("[user] Hello, from my app!"))
    Add-Check $Checks "shell: foreground sleep interrupted by Ctrl+C" ($Text.Contains("[user] interrupted"))
    Add-Check $Checks "shell: two shells exited and prompts advanced" `
        (([regex]::Matches($Text, [regex]::Escape("[user] shell exit"))).Count -ge 2 -and
         ([regex]::Matches($Text, [regex]::Escape("[user] snakeos:"))).Count -ge 5)
    Add-Check $Checks "shell: mount listing, relative paths, directory and file commands" `
        ($Text.Contains("[user] tmp/") -and $Text.Contains("[user] /tmp/a") -and $Text.Contains("[user] -        5 msg") -and $Text.Contains("[user] ENOENT"))
    Add-Check $Checks "Snake: user ELF, fruit, pause, restart, save and reload" `
        ($Text.Contains("[user] snake: fruit") -and $Text.Contains("[user] snake: paused") -and
         $Text.Contains("[user] snake: round over") -and $Text.Contains("[user] snake: best restored") -and
         -not $Text.Contains("[user] snake: save failed"))
    Add-Check $Checks "gfx: mouse click and clean shell input after release" `
        ($Text.Contains("[user] gfx button down") -and $Text.Contains("[user] gfx button up") -and $Text.Contains("[user] clean"))
    Add-Check $Checks "gfx: ownership and console restore" `
        ($Text.Contains("[user] gfx ownership ok") -and $Text.Contains("[user] gfx console restored"))
    Add-Check $Checks "PID 1: respawned first shell, reaped orphan, finished verify" `
        ($Text.Contains("[user] init: respawning shell") -and $Text.Contains("[user] init: resident verify ok"))
}
