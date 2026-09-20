# twn fleet — actual hardware (inventoried via SSH, 2026-08-30)

Read: this is the REAL compute the needs watchlist must support. It is NOT enterprise rack
gear — it is three converted desktop boards + two mini PCs, upgraded with 10G/SFP+ NICs and
high RAM, running Proxmox VE (PVE) across a trunked VLAN fabric behind a VyOS router.

Inventory source: `ssh root@` each node, `lspci`/`lscpu`/`free`/`lsblk`/`qm`/`pct` as root via
the existing SSH agent (no credentials read or committed).

## Hosts

| host | IP | chassis | CPU | threads | RAM | storage | 10G/25G+ Nice | mgmt |
|---|---|---|---|---|---|---|---|---|
| twnhost1 | 10.0.101.2 | Gigabyte B550 Aorus Pro V2 (ATX) | AMD Ryzen 7 5700X | 16 | 125 GiB | 1× 1.8T NVMe (CT2000P3) | **Mellanox ConnectX-5 ×2** (MT27800, 100G-class) | RTL8125 2.5G |
| twnhost2 | 10.0.101.3 | MSI PRO A620M-E (ATX) | AMD Ryzen 5 8600G | 12 | 60 GiB | 500G SATA SSD + 256G + 954G NVMe | **Intel 82599ES ×2 (10G SFP+)** | RTL8111 1G |
| twnhost3 | 10.0.101.4 | Gigabyte Z690 Aorus Pro DDR4 (ATX) | Intel i7-12700KF | 20 | 31 GiB | 1T NVMe + 512G + 256G | **Intel 82599ES ×2 (10G SFP+)** | I225-V 2.5G |
| mini1 | 10.0.103.2 | Aoostar Venus series (mini) | Intel i5-12600H (P+E) | 16 | 31 GiB | 480G SATA SSD + 1.9T NVMe | 2× Intel I226-V (2.5G) | — |
| mini2 | 10.0.103.3 | GMKtec NucBox K6 (mini) | AMD Ryzen 7 7840HS | 16 | 28 GiB | 1× 1T NVMe (CT1000P3) | 2× RTL8125 (2.5G) | — |

All five share the admin/trunk VLAN 10.5.45.0/24 (`vmbr1`), each on a NIC bond of the two
10G/SFP+/2.5G ports trunked through the switch. `vmbr0` is the LAN bridge with the service
VLAN set (see VLAN fabric below).

## Network (VyOS at 10.0.2.1; SSH publickey denied — no root key for it, NOT probed further)

Per-host bridges/vlans observed (names matching service taste):
- `GlobalSOC`, `twnprod`, `twndev`, `paasnwk`, `sharednwk`, `ctrlpane`, `transport`, `git` — service VLANs trunked on `bond0`.
- On mini1: extra VLANs `vlan745/746/747` → `tcbilling`, `ptyktos`, `tcportal`; mini2 adds `vlan200` `snursery`.
- bonding: both 10G/SFP+ ports bonded (active-backup; MAC shared). 10.5.45.0/24 is the multi-node admin fabric.

The empty `vyos-tas1` VM (VM 101 on twnhost1, stopped) suggests a VyOS instance that can be
turned into the router the network already expects.

## Workloads (running, at inventory time)

**twnhost1** — VM 100 `ai-nervous-system`, VM 105 `pangolin-twn`; LXC: gitlab-twn1, powerdns-tas1,
mattermost-twn, unbound-tas1, zammad-twn-it, netbox-twn, openobserve-twn, valkey1, meilisearch1,
mail-tascloud-psql, ghost-twn, mail valkey/meilisearch.

**twnhost2** — LXC: keycloak, wazuh, apt-cacher-ng, vaultwarden-twn, msp-portal, kanidm,
devlake-twngroup, grafana-twn, tascloud-dev, zammad-tascloud, psql18-twnauth, tc-portal-meili/psql.

**twnhost3** — LXC: netbird-lxc, kasm1-twn, alpine-nextcloud-twn, netbird-control-pane-twn,
sonarqube-twn, lorelake1/2, influxdb, psql1-twn-mail, ghost-tiic.

**mini1** — VM 200 `compute1-mini1`; LXC: hermesagent1, ptyktos-meteroid-api/sidecar, tc-meteroid.
**mini2** — VM 201 `compute2-mini2`; LXC: snursery-netbird-proxy, checkmate, databasus,
searxng-ai, hermesagent3, langfuse, pihole-snursury, tc-ptyktos-clickhouse/psql.

## What the needs watchlist should therefore optimise for

Buying decisions should target (in order):
1. **10GbE/25GbE/100GbE NICs** — the fleet runs 10G SFP+ (82599ES) and 100G-class (ConnectX-5).
   Mellanox ConnectX-3/4/5 and Intel 82599/X520/X710 are the on-fleet family.
2. **Mini PCs** (Minisforum MS-01/MS-A1, GMKtec, Aoostar, Beelink) — the 103.x nodes are already
   mini form factor; more compute in the same footprint beats rack gear.
3. **Converted-desktop sleepers** (B550/Z690/A620 boards, high-RAM) — big RAM + 10G NIC is the
   existing winning formula; OptiPlex/EliteDesk 10G upgrades fit directly.
4. **DDR4/DDR5 ECC + high-capacity NVMe** — nodes run 28–125 GiB; RAM and 1-2T NVMe are the
   actual bottleneck.
5. **Enterprise servers only when** a Mellanox card / 8+ bay chassis / GPU slot is the point —
   the fleet already proved desktops outperform them for this workload mix.

Unified by the needs file (`tcofold/needs.homelab`); the buy/don't-buy verdicts in the sweep
report against THIS hardware, not against the R730xd baseline of the original seed doc.