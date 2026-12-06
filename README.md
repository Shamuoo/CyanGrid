CYANGRID



WARNING - AI-GENERATED PROJECT NOTICE:

Significant portions of CyanGrid's codebase, scripts, and documentation were generated with the assistance of AI. Please review scripts and commands carefully before running them on production hardware or drives containing irreplaceable data.



A distributed cluster operating system and unified NAS built in Rust on a minimal Linux base. CyanGrid combines mixed hardware—from modern multi-GPU workstations to early-2000s 32-bit PCs—into a single logical computer with pooled storage, distributed compute, and zero-config networking.



------------------------------------------------------------------------

EDITIONS

------------------------------------------------------------------------



1. CyanGrid Node OS (node)

   Base OS & Kernel: Debian 13 Trixie (Linux 6.12 LTS) for amd64/arm64; Debian 12 Bookworm (Linux 6.1 LTS PAE) for i386

   Default Resource Cap: 90% (10% OS headroom)

   Role: Headless compute & storage worker (prioritized first by the scheduler)



2. CyanGrid Terminal OS (terminal)

   Base OS & Kernel: Debian 13 Trixie + XFCE desktop, LightDM, Firefox, Thunar

   Default Resource Cap: 70% (30% UI headroom)

   Role: Daily-driver Linux desktop, cluster controller, and overflow worker



3. Userspace Daemon (install.sh)

   Base OS & Kernel: Any existing Debian/Ubuntu Linux host

   Default Resource Cap: Configurable

   Role: Joins existing machines into the same cluster fabric



------------------------------------------------------------------------

KEY FEATURES

------------------------------------------------------------------------



Unified Storage & Vintage-Friendly NAS:

- Local Disk Pooling (mergerfs): Assign drives Unraid-style roles (pool, parity, cache, ignore) under /mnt/disks/ and merge them at /mnt/cyangrid/pool with selectable policies (mfs, epmfs, ff) and minfreespace=1G for smaller drives.

- Cross-Node Cluster Drive: Local pools auto-export over NFS and merge into a single shared /mnt/cyangrid/cluster directory across all nodes.

- Samba (SMB) + .RecycleBin: Access the unified cluster drive from Windows, macOS, or mobile at \\<node-ip>\cluster with built-in recycle bin protection.

- SnapRAID Parity Protection: Per-node parity with nightly delete-threshold-guarded syncs (3:00 AM) and automatic blocksize 512 on 32-bit nodes to stay within low RAM limits.

- Nightly Cache Mover: Automatically flushes hot writes from /mnt/cyangrid/cache to /mnt/cyangrid/pool at 2:00 AM before SnapRAID runs.

- Visual Drive Rack & S.M.A.R.T.: Monitor drive health, temperatures, and power-on hours across every node (smartctl --json -n standby), run remote S.M.A.R.T. self-tests, format drives (ext4), evacuate failing disks, and configure hdparm idle spin-down.



Zero-Config Networking & Compute:

- Multi-Path Discovery: Combines UDP broadcast, subnet scanning, manual linking, and direct Ethernet auto-pairing (link-local IPv4 169.254.0.0/16).

- Cluster Security: Optional shared cluster_token to block unauthorized pairing and remote command execution on shared LANs.

- Distributed Compute: Multi-core CPU execution (rayon), multi-GPU compute (wgpu), and remote shell dispatch via the Web Console or cyangrid-run from Terminal OS.



Built for Excess & Vintage Hardware:

- Bootable ISO (UEFI + Legacy BIOS): Works directly from a Ventoy USB or flashed drive. cyangrid-install auto-detects UEFI (GPT) vs. Legacy BIOS (MBR).

- Early-2000s i386 Ready: Includes zram compressed RAM swap (lz4), dead-CMOS clock sync (cyangrid-time-sync), GRUB Safe Mode, and legacy NIC firmware.

- Simple Settings Everywhere: Configure any node from http://<node-ip>:7422/settings, via the boot hotkey (Ctrl+Alt+S / F2), or by running sudo cyangrid-settings.

- GitHub OTA Rolling Updates: Nodes automatically check https://github.com/Shamuoo/CyanGrid/releases every 6 hours (staggered) with SHA256 verification and automatic rollback on failure.



------------------------------------------------------------------------

QUICK START

------------------------------------------------------------------------



Option 1: Install from Bootable ISO (Bare Metal / Vintage PC)

1. Download the latest cyangrid-node-<arch>.iso or cyangrid-terminal-<arch>.iso from:

   https://github.com/Shamuoo/CyanGrid/releases

2. Drop the ISO onto a Ventoy USB drive (or flash it to a USB/CD-R) and boot the target machine.

3. Install permanently to the internal drive:

   - Node OS (Headless):

     sudo cyangrid-install

   - Terminal OS (Desktop):

     Double-click "Install CyanGrid OS" on the desktop (Calamares) or run sudo cyangrid-install.

4. Unplug the USB and reboot.



Option 2: Install on an Existing Linux System

   git clone https://github.com/Shamuoo/CyanGrid.git

   cd CyanGrid

   chmod +x install.sh

   ./install.sh



The script automatically installs system dependencies (mergerfs, snapraid, smartmontools, samba, nfs, Vulkan), bootstraps Rust if missing, builds CyanGrid in release mode, and enables all systemd services.



Joining Additional Nodes:

On any new node, join an existing cluster using the first node's IP:

   sudo cyangrid-join <node-1-ip>



------------------------------------------------------------------------

DAILY USAGE & ENDPOINTS

------------------------------------------------------------------------



Web Console:           http://<node-ip>:7422

Simple Node Settings:  http://<node-ip>:7422/settings

SMB Network Share:     \\<node-ip>\cluster

Local Storage Pool:    /mnt/cyangrid/pool

Unified Cluster Drive: /mnt/cyangrid/cluster

Config File:           /etc/cyangrid/cyangrid-config.json



Useful CLI Commands:

- sudo cyangrid-settings   : Open the interactive terminal settings menu

- sudo cyangrid-install    : Install live ISO permanently to an internal drive

- sudo cyangrid-join <ip>  : Pair this node with an existing cluster

- sudo cyangrid-update     : Manually check and apply the latest GitHub OTA release

- cyangrid-run <command>   : Offload a shell command to the least-busy headless node



------------------------------------------------------------------------

NETWORK PORTS

------------------------------------------------------------------------



7421 (TCP)     : Task dispatch & GetManifest heartbeats

7422 (TCP)     : Web Console (/) & Node Settings (/settings)

7423 (UDP)     : Peer discovery broadcast

2049 (TCP/UDP) : NFS cross-node storage

445  (TCP)     : Samba (SMB) unified cluster share



------------------------------------------------------------------------

BUILDING ISOS LOCALLY

------------------------------------------------------------------------



On a Debian/Ubuntu host with debootstrap, squashfs-tools, xorriso, grub-pc-bin, grub-efi-amd64-bin, and mtools:



Headless Node OS (64-bit):

   sudo ./build-iso.sh amd64 node



Desktop Terminal OS (64-bit):

   sudo ./build-iso.sh amd64 terminal



Vintage 32-bit Node OS:

   sudo ./build-iso.sh i386 node



------------------------------------------------------------------------

ROADMAP

------------------------------------------------------------------------



- Phase 1-2 (Built): Dual-edition bootable ISOs, i386 vintage pack, mergerfs + SnapRAID + Samba NAS, Visual Drive Rack, S.M.A.R.T. controls, and GitHub OTA rolling updates.

- Phase 3 (Next): Pre-installed Tailscale/Headscale backup mesh across separate modems, graceful node drain/forget lifecycle, and configurable physical topology dashboard.

- Phase 4: Weighted heterogeneous chunking with work-stealing, persistent job queue, device-feature routing, and cluster services (media/local AI).

- Phase 5: PXE network boot, ARM SBC .img builds, and cyangrid-lite for routers, phones, and low-resource hardware.



------------------------------------------------------------------------

Designed by Cyan Tech
