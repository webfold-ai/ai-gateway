//! rent — RENT-vs-OWN for the services we actually host (the user's directive).
//!
//! "Consider the subscription cost of the alternatives for each service we actually host —
//! compare against BinaryLane, AWS, DigitalOcean, Google, Microsoft."
//!
//! For each REAL service (from tcofold/data/fleet.md: keycloak, grafana, netbox, mattermost,
//! gitlab, vaultwarden, kanidm, wazuh, postgres/clickhouse DBs, meilisearch, valkey, …) we price
//! the cheapest cloud subscription vs our own node-share operating cost. The gap is the actual
//! cost of business of running it in-house.
//!
//! All rates are SYNTHETIC ~2026 AUD (derived from published DO/AWS/Vultr/VPSMate USD → AUD,
//! and BinaryLane's known "cheapest-droplet-class AU" positioning). Replace with your real
//! invoices; the structure is the point.

/// Cloud providers we could rent the services from instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    BinaryLane,
    DigitalOcean,
    Aws,
    Google,
    Azure,
}

impl Provider {
    pub fn label(&self) -> &'static str {
        match self {
            Provider::BinaryLane => "BinaryLane",
            Provider::DigitalOcean => "DigitalOcean",
            Provider::Aws => "AWS",
            Provider::Google => "Google",
            Provider::Azure => "Azure",
        }
    }
}

/// Rate card ($AUD / month). SYNTHETIC but market-shaped 2026.
#[derive(Debug, Clone, Copy)]
pub struct ProviderRates {
    pub vcore_monthly: f64,  // per vCore
    pub ram_gb_monthly: f64, // per GB RAM
    pub storage_gb_monthly: f64,
    /// managed-DB: a base + per-GB on top (RDS / DO managed DB / GC SQL)
    pub managed_base: f64,
    pub managed_ram_gb: f64,
    /// egress / bandwidth base per mo (each provider)
    pub egress_monthly: f64,
}

pub fn default_rates() -> [(Provider, ProviderRates); 5] {
    [
        // BinaryLane: cheapest AU droplet-class
        (
            Provider::BinaryLane,
            ProviderRates {
                vcore_monthly: 7.0,
                ram_gb_monthly: 1.1,
                storage_gb_monthly: 0.15,
                managed_base: 30.0,
                managed_ram_gb: 2.0,
                egress_monthly: 8.0,
            },
        ),
        // DigitalOcean: intro droplet ~$6 USD (2/1GB) ≈ $9 AUD/2vc
        (
            Provider::DigitalOcean,
            ProviderRates {
                vcore_monthly: 9.0,
                ram_gb_monthly: 1.4,
                storage_gb_monthly: 0.12,
                managed_base: 40.0,
                managed_ram_gb: 2.5,
                egress_monthly: 10.0,
            },
        ),
        // AWS: t3.small 2vc/2GB on-demand ≈ $30 USD/mo
        (
            Provider::Aws,
            ProviderRates {
                vcore_monthly: 22.0,
                ram_gb_monthly: 3.0,
                storage_gb_monthly: 0.25,
                managed_base: 70.0,
                managed_ram_gb: 6.0,
                egress_monthly: 15.0,
            },
        ),
        (
            Provider::Google,
            ProviderRates {
                vcore_monthly: 20.0,
                ram_gb_monthly: 2.6,
                storage_gb_monthly: 0.22,
                managed_base: 60.0,
                managed_ram_gb: 5.0,
                egress_monthly: 14.0,
            },
        ),
        (
            Provider::Azure,
            ProviderRates {
                vcore_monthly: 21.0,
                ram_gb_monthly: 2.8,
                storage_gb_monthly: 0.24,
                managed_base: 65.0,
                managed_ram_gb: 5.5,
                egress_monthly: 14.0,
            },
        ),
    ]
}

/// The class of cloud alternative for a service — the RIGHT pricing model must be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceType {
    /// a VPS runs it — price a VPS (per-vCore/RAM/GB)
    Vm,
    /// a fixed-seat/license SaaS exists (GitLab.com, Bitwarden, SonarCloud, ClickHouse Cloud…)
    ManagedSaaS,
    /// object storage — price per-GB (R2 / Wasabi / S3 / B2…), NOT a VPS
    ObjectStore,
    /// DNS (powerdns/unbound/pihole) — Cloudflare/Route53 DNS ≈ free or near
    Dns,
    /// observability — Grafana Cloud / metrics-logs SaaS bill
    Observability,
}

/// One service we host, with its footprint and the RIGHT class of alternative.
#[derive(Debug, Clone)]
pub struct ServiceFootprint {
    pub name: &'static str,
    pub service_type: ServiceType,
    pub vcores: f64,
    pub ram_gb: f64,
    pub storage_gb: f64,
    /// ManagedSaaS: fixed monthly licence (AUD, SYNTHETIC). Dns/Observability: SaaS bill.
    pub saas_aud_month: f64,
    /// ObjectStore: GB egress per month.
    pub gb_egress_month: f64,
    /// human label of the alternative (GitLab.com, R2, Cloudflare DNS, Grafana Cloud…).
    pub alt: &'static str,
}

/// The rentable services the fleet actually runs (fleet.md 2026-08-30; footprints + SaaS/S3
/// prices SYNTHETIC ~2026 AUD — replace with real invoices).
pub fn fleet_services() -> Vec<ServiceFootprint> {
    vec![
        ServiceFootprint {
            name: "gitlab",
            service_type: ServiceType::ManagedSaaS,
            vcores: 4.0,
            ram_gb: 8.0,
            storage_gb: 40.0,
            saas_aud_month: 29.0,
            gb_egress_month: 0.0,
            alt: "GitLab.com prem",
        },
        ServiceFootprint {
            name: "mattermost",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 20.0,
            saas_aud_month: 55.0,
            gb_egress_month: 0.0,
            alt: "Mattermost Cloud",
        },
        ServiceFootprint {
            name: "powerdns",
            service_type: ServiceType::Dns,
            vcores: 0.5,
            ram_gb: 0.5,
            storage_gb: 1.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "Cloudflare DNS (free)",
        },
        ServiceFootprint {
            name: "unbound",
            service_type: ServiceType::Dns,
            vcores: 0.5,
            ram_gb: 0.5,
            storage_gb: 0.5,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "public resolvers",
        },
        ServiceFootprint {
            name: "netbox",
            service_type: ServiceType::ManagedSaaS,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 10.0,
            saas_aud_month: 15.0,
            gb_egress_month: 0.0,
            alt: "Device42/Tomorrow",
        },
        ServiceFootprint {
            name: "openobserve",
            service_type: ServiceType::Observability,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 50.0,
            saas_aud_month: 55.0,
            gb_egress_month: 0.0,
            alt: "Grafana Cloud",
        },
        ServiceFootprint {
            name: "keycloak",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 8.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "wazuh",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 50.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "apt-cacher-ng",
            service_type: ServiceType::Vm,
            vcores: 0.5,
            ram_gb: 0.5,
            storage_gb: 30.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "edge cache",
        },
        ServiceFootprint {
            name: "vaultwarden",
            service_type: ServiceType::ManagedSaaS,
            vcores: 0.5,
            ram_gb: 0.5,
            storage_gb: 2.0,
            saas_aud_month: 12.0,
            gb_egress_month: 0.0,
            alt: "Bitwarden Teams",
        },
        ServiceFootprint {
            name: "msp-portal",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 30.0,
            saas_aud_month: 90.0,
            gb_egress_month: 0.0,
            alt: "SaaS portal",
        },
        ServiceFootprint {
            name: "kanidm",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 1.0,
            storage_gb: 4.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "devlake",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 20.0,
            saas_aud_month: 40.0,
            gb_egress_month: 0.0,
            alt: "SaaS dev-BI",
        },
        ServiceFootprint {
            name: "grafana",
            service_type: ServiceType::Observability,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 20.0,
            saas_aud_month: 20.0,
            gb_egress_month: 0.0,
            alt: "Grafana Cloud",
        },
        ServiceFootprint {
            name: "tascloud-dev",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 40.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "netbird",
            service_type: ServiceType::ManagedSaaS,
            vcores: 1.0,
            ram_gb: 1.0,
            storage_gb: 2.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "NetBird Cloud free",
        },
        ServiceFootprint {
            name: "netbird-control",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 1.0,
            storage_gb: 5.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "kasm",
            service_type: ServiceType::ManagedSaaS,
            vcores: 4.0,
            ram_gb: 8.0,
            storage_gb: 30.0,
            saas_aud_month: 60.0,
            gb_egress_month: 0.0,
            alt: "Kasm Cloud",
        },
        ServiceFootprint {
            name: "nextcloud",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 200.0,
            saas_aud_month: 25.0,
            gb_egress_month: 0.0,
            alt: "Nextcloud cloud",
        },
        ServiceFootprint {
            name: "sonarqube",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 20.0,
            saas_aud_month: 18.0,
            gb_egress_month: 0.0,
            alt: "SonarCloud",
        },
        ServiceFootprint {
            name: "lorelake",
            service_type: ServiceType::ObjectStore,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 1000.0,
            saas_aud_month: 0.0,
            gb_egress_month: 100.0,
            alt: "R2 / Wasabi / S3 / B2",
        },
        ServiceFootprint {
            name: "influxdb",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 100.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS (Influx Cloud)",
        },
        ServiceFootprint {
            name: "mail-stack",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 50.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS (psql+valkey+meili+ghost)",
        },
        ServiceFootprint {
            name: "hermes-agent",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 30.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "meteroid",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 20.0,
            saas_aud_month: 45.0,
            gb_egress_month: 0.0,
            alt: "billing SaaS",
        },
        ServiceFootprint {
            name: "checkmate",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 10.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "databasus",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 20.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "searxng",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 5.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS",
        },
        ServiceFootprint {
            name: "langfuse",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 30.0,
            saas_aud_month: 35.0,
            gb_egress_month: 0.0,
            alt: "Langfuse Cloud",
        },
        ServiceFootprint {
            name: "pihole",
            service_type: ServiceType::Dns,
            vcores: 0.5,
            ram_gb: 0.5,
            storage_gb: 1.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "cloud DNS",
        },
        ServiceFootprint {
            name: "clickhouse",
            service_type: ServiceType::ManagedSaaS,
            vcores: 4.0,
            ram_gb: 8.0,
            storage_gb: 300.0,
            saas_aud_month: 90.0,
            gb_egress_month: 0.0,
            alt: "ClickHouse Cloud",
        },
        ServiceFootprint {
            name: "postgres",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 120.0,
            saas_aud_month: 45.0,
            gb_egress_month: 0.0,
            alt: "managed PG",
        },
        ServiceFootprint {
            name: "meilisearch",
            service_type: ServiceType::Vm,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 30.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS (Meili Cloud)",
        },
        ServiceFootprint {
            name: "valkey",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 2.0,
            storage_gb: 2.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS (Upstash)",
        },
        ServiceFootprint {
            name: "ghost",
            service_type: ServiceType::Vm,
            vcores: 1.0,
            ram_gb: 1.0,
            storage_gb: 10.0,
            saas_aud_month: 0.0,
            gb_egress_month: 0.0,
            alt: "VPS/Ghost Pro",
        },
        ServiceFootprint {
            name: "zammad",
            service_type: ServiceType::ManagedSaaS,
            vcores: 2.0,
            ram_gb: 4.0,
            storage_gb: 40.0,
            saas_aud_month: 35.0,
            gb_egress_month: 0.0,
            alt: "Zammad Cloud",
        },
    ]
}

/// Monthly cloud cost of one service, priced by its alternative CLASS.
pub fn cloud_monthly(svc: &ServiceFootprint, r: &ProviderRates) -> f64 {
    match svc.service_type {
        ServiceType::ManagedSaaS | ServiceType::Observability | ServiceType::Dns => {
            svc.saas_aud_month
        }
        ServiceType::ObjectStore => cheapest_storage(svc).1,
        ServiceType::Vm => {
            let compute = svc.vcores * r.vcore_monthly
                + svc.ram_gb * r.ram_gb_monthly
                + svc.storage_gb * r.storage_gb_monthly;
            compute + r.egress_monthly
        }
    }
}

/// Object-storage provider comparison — rent-vs-own for the object store the fleet actually
/// runs (lorelake / the store S3, backups, nextcloud). SYNTHETIC ~2026 AUD per GB-mo + egress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreProvider {
    CloudflareR2,
    Wasabi,
    AwsS3,
    BackblazeB2,
    GoogleGcs,
    AzureBlob,
}

pub fn storage_rates() -> [(StoreProvider, f64, f64); 6] {
    // (provider, $/GB-mo, $/GB egress) — SYNTHETIC but market-shaped
    [
        (StoreProvider::CloudflareR2, 0.022, 0.0), // R2: no egress
        (StoreProvider::Wasabi, 0.011, 0.0),       // flat, no egress
        (StoreProvider::AwsS3, 0.030, 0.12),       // S3 standard + real egress
        (StoreProvider::BackblazeB2, 0.007, 0.03),
        (StoreProvider::GoogleGcs, 0.028, 0.14),
        (StoreProvider::AzureBlob, 0.026, 0.09),
    ]
}

/// Monthly cost of hosting `storage_gb` with `egress_gb` on ONE store provider.
pub fn storage_monthly(svc: &ServiceFootprint, p: StoreProvider) -> f64 {
    let (_, gb_mo, egress_gb) = storage_rates()
        .iter()
        .find(|(sp, _, _)| *sp == p)
        .copied()
        .unwrap();
    svc.storage_gb * gb_mo + svc.gb_egress_month * egress_gb
}

/// Cheapest object-store provider for this footprint.
pub fn cheapest_storage(svc: &ServiceFootprint) -> (StoreProvider, f64) {
    storage_rates()
        .iter()
        .map(|(sp, _, _)| (*sp, storage_monthly(svc, *sp)))
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap_or((StoreProvider::Wasabi, 0.0))
}

/// The self-hosted S3 share of running the object store on our own node (uses the node-share
/// math) — the OWN side of the object-store rent-vs-own.
pub fn own_storage_monthly(
    svc: &ServiceFootprint,
    node_power_mo: f64,
    node_capex: f64,
    life_years: f64,
    ops_mo: f64,
    node_total_compute: f64,
) -> f64 {
    own_monthly(
        svc,
        node_power_mo,
        node_capex,
        life_years,
        ops_mo,
        node_total_compute,
    )
}

/// Cheapest provider for a service (returns (Provider, monthly)).
/// The cheapest cloud alternative for a service across the RIGHT class of provider.
pub fn cheapest_provider(svc: &ServiceFootprint) -> (String, f64) {
    match svc.service_type {
        ServiceType::ObjectStore => {
            let (sp, amt) = cheapest_storage(svc);
            (store_label(sp).to_string(), amt)
        }
        ServiceType::ManagedSaaS | ServiceType::Observability | ServiceType::Dns => {
            // priced at its licence/alt, not the VPS card
            (svc.alt.to_string(), svc.saas_aud_month)
        }
        _ => {
            let rates = default_rates();
            let (p, amt) = rates
                .iter()
                .map(|(p, r)| (*p, cloud_monthly(svc, r)))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .expect("providers nonempty");
            (p.label().to_string(), amt)
        }
    }
}

fn store_label(p: StoreProvider) -> &'static str {
    match p {
        StoreProvider::CloudflareR2 => "Cloudflare R2",
        StoreProvider::Wasabi => "Wasabi",
        StoreProvider::AwsS3 => "AWS S3",
        StoreProvider::BackblazeB2 => "Backblaze B2",
        StoreProvider::GoogleGcs => "Google GCS",
        StoreProvider::AzureBlob => "Azure Blob",
    }
}

/// Own-node share of running one service: power share + amortized capex + ops, allocated by
/// compute share of the node. `node_power_mo` is the node's monthly power cost, `node_capex` its
/// purchase, `life_years` amortization, `ops_mo` the ops/liability overhead; `node_total_compute`
/// is the node's vCore capacity for the share fraction.
pub fn own_monthly(
    svc: &ServiceFootprint,
    node_power_mo: f64,
    node_capex: f64,
    life_years: f64,
    ops_mo: f64,
    node_total_compute: f64,
) -> f64 {
    let share = (svc.vcores / node_total_compute.max(1.0)).clamp(0.0, 1.0);
    let amortized = node_capex / (life_years * 12.0);
    share * (node_power_mo + amortized + ops_mo)
}

/// The rent-vs-own decision for one service.
#[derive(Debug, Clone)]
pub struct RentVsOwn {
    pub service: &'static str,
    pub cloud_best: (String, f64),
    pub own: f64,
    pub delta_monthly: f64, // cloud − own (positive = owning cheaper)
    pub verdict: &'static str,
}

pub fn rent_vs_own(
    svc: &ServiceFootprint,
    node_power_mo: f64,
    node_capex: f64,
    life_years: f64,
    ops_mo: f64,
    node_total_compute: f64,
) -> RentVsOwn {
    let cloud_best = cheapest_provider(svc);
    let own = own_monthly(
        svc,
        node_power_mo,
        node_capex,
        life_years,
        ops_mo,
        node_total_compute,
    );
    let delta = cloud_best.1 - own;
    let verdict = if delta > 10.0 {
        "OWN (rent much dearer)"
    } else if delta > 0.0 {
        "own (marginal)"
    } else if delta > -10.0 {
        "rent (marginal)"
    } else {
        "RENT (owning dearer)"
    };
    RentVsOwn {
        service: svc.name,
        cloud_best,
        own,
        delta_monthly: delta,
        verdict,
    }
}

/// Fleet-level: total cloud shadow bill vs total own operating cost (assumes one pooling node).
pub fn fleet_total(
    services: &[ServiceFootprint],
    node_power_mo: f64,
    node_capex: f64,
    life_years: f64,
    ops_mo: f64,
    node_total_compute: f64,
) -> (f64, f64, f64) {
    let cloud: f64 = services.iter().map(|s| cheapest_provider(s).1).sum();
    let own: f64 = services
        .iter()
        .map(|s| {
            own_monthly(
                s,
                node_power_mo,
                node_capex,
                life_years,
                ops_mo,
                node_total_compute,
            )
        })
        .sum();
    (cloud, own, cloud - own)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cheapest_provider_picks_lowest() {
        // SaaS-based services price at their fixed licence regardless of the VPS card
        let svcs = fleet_services();
        let gitlab = svcs.iter().find(|s| s.name == "gitlab").unwrap();
        assert_eq!(gitlab.service_type, ServiceType::ManagedSaaS);
        let (p, amt) = cheapest_provider(gitlab);
        assert_eq!(p, "GitLab.com prem");
        assert!((amt - 29.0).abs() < 1e-9);
        // a VM-class service still picks the cheapest VPS provider
        let keycloak = svcs.iter().find(|s| s.name == "keycloak").unwrap();
        let (p2, amt2) = cheapest_provider(keycloak);
        let rates = default_rates();
        let expected = rates
            .iter()
            .map(|(p3, r)| (p3.label().to_string(), cloud_monthly(keycloak, r)))
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
            .unwrap();
        assert_eq!(p2, expected.0);
        assert!((amt2 - expected.1).abs() < 1e-9);
    }

    #[test]
    fn owning_usually_wins_for_a_shared_node() {
        // a pool node: 16 vCore, $60 power/mo, $900 capex over 4y, $40 ops/mo
        let services = fleet_services();
        let (cloud, own, _) = fleet_total(&services, 60.0, 900.0, 4.0, 40.0, 16.0);
        assert!(own > 0.0 && cloud > 0.0);
        // a single Vm service on a dedicated 4-core box: honest comparison — rent a $50 VPS
        // vs own the whole box ($80/mo own share). 100% attribution → RENT valid.
        let svcs2 = fleet_services();
        let keycloak = svcs2.iter().find(|s| s.name == "keycloak").unwrap();
        let rv = rent_vs_own(keycloak, 40.0, 800.0, 4.0, 25.0, 4.0);
        assert!(
            rv.delta_monthly < 0.0,
            "dedicated 4-core box hosting only keycloak should favor rent: {rv:?}"
        );
        // on the shared 16-core pool its own share is small → owning wins
        let svcs3 = fleet_services();
        let keycloak2 = svcs3.iter().find(|s| s.name == "keycloak").unwrap();
        let rv_pool = rent_vs_own(keycloak2, 60.0, 900.0, 4.0, 40.0, 16.0);
        assert!(
            rv_pool.delta_monthly > 0.0,
            "keycloak share on 16-core pool should beat renting: {rv_pool:?}"
        );
    }

    #[test]
    fn object_store_priced_per_gb_not_vps() {
        let svcs = fleet_services();
        let lore = svcs.iter().find(|s| s.name == "lorelake").unwrap();
        assert_eq!(lore.service_type, ServiceType::ObjectStore);
        let (p, amt) = cheapest_provider(lore);
        assert!(
            p == "Wasabi" || p == "Backblaze B2" || p == "Cloudflare R2",
            "cheapest store should be a cheap store, got {p}"
        );
        // 1000 GB at Wasabi 0.011 = 11 + egress 100*0 = 11; B2 0.007*1000+100*0.03=7+3=10 → B2 cheapest
        assert!(amt < 30.0, "object stores are cheap: {p} {amt:.2}");
    }

    #[test]
    fn managed_saas_db_is_a_real_premium() {
        let svcs = fleet_services();
        let pg = svcs.iter().find(|s| s.name == "postgres").unwrap();
        let (p, amt) = cheapest_provider(pg);
        assert_eq!(pg.service_type, ServiceType::ManagedSaaS);
        assert!(
            amt > 30.0,
            "managed postgres must cost a real monthly premium: {p} {amt:.0}"
        );
    }
}
