//! Parts catalog — per-part price, resale, power, and failure assumptions.
//!
//! Every price here is a SYNTHETIC placeholder (a named constant, not a measurement) until a
//! real AU market pass replaces it: the seed's own guidance is "use actual Australian data".
//! The structure is what matters — each part carries  { buy_aud, resale_aud, add_w, life_hours }.
//! `tainted: true` on every entry signals "placeholder, not measured".

use crate::spec::{CoreClass, DriveType};

#[derive(Debug, Clone)]
pub struct Part {
    pub name: &'static str,
    pub buy_aud: f64,
    pub resale_aud: f64,
    pub add_w: f64,
    pub life_hours: f64,
    /// synthetic = placeholder constant, not a measured AU market price
    pub tainted: bool,
}

/// RAM price per GB by class. SYNTHETIC (AU street, ECC DDR4 RDIMM ~2026).
pub fn ram_price_aud(per_gb: f64) -> Part {
    Part {
        name: "RAM",
        buy_aud: per_gb * 24.0,
        resale_aud: per_gb * 10.0,
        add_w: per_gb * 0.45,
        life_hours: 87600.0,
        tainted: true,
    }
}

/// CPU pair — approximation by efficiency class. SYNTHETIC.
pub fn cpu_pair(class: CoreClass) -> Part {
    // Silver/Gold/Platinum rough AU used-pair street prices, 2026.
    let buy = match class {
        CoreClass::Silver => 220.0,
        CoreClass::Gold => 380.0,
        CoreClass::Platinum => 620.0,
        CoreClass::E5 => 90.0,
        CoreClass::E => 60.0,
        CoreClass::Unknown => 120.0,
    };
    let w = match class {
        CoreClass::Silver => 165.0, // pair, load
        CoreClass::Gold => 190.0,
        CoreClass::Platinum => 240.0,
        CoreClass::E5 => 220.0,
        CoreClass::E => 90.0,
        CoreClass::Unknown => 180.0,
    };
    Part {
        name: "CPU pair",
        buy_aud: buy,
        resale_aud: buy * 0.45,
        add_w: w,
        life_hours: 70000.0,
        tainted: true,
    }
}

/// Extra single CPU for an upgrade (adds on top of a pair). SYNTHETIC.
pub fn extra_cpu(class: CoreClass) -> Part {
    let mut p = cpu_pair(class);
    p.buy_aud *= 0.6;
    p.resale_aud *= 0.6;
    p.add_w *= 0.5;
    p.name = "extra CPU";
    p
}

/// Storage — the consumer-vs-enterprise and M.2-RAID question.
/// `capacity_gb`, `kind`. Resale is much worse on consumer (no demand after burn-in).
pub fn storage(capacity_gb: u32, kind: DriveType, count: u32) -> (Part, f64) {
    // per-disk price, power, and implied lifespan. SYNTHETIC 2026 AU street.
    let (per_gb, add_w_per, life, resale_factor) = match kind {
        DriveType::Ssd => (0.11, 4.5, 73000.0, 0.30), // consumer SATA SSD
        DriveType::Nvme => (0.13, 8.0, 73000.0, 0.40), // M.2/U.2 NVMe
        DriveType::Hdd => (0.045, 8.5, 43800.0, 0.35), // consumer HDD (e.g. 16-20TB)
        DriveType::SasSsd => (0.16, 7.0, 87600.0, 0.55), // enterprise SAS SSD (high resale)
        DriveType::SasHdd => (0.07, 10.0, 87600.0, 0.50), // enterprise SAS HDD
        DriveType::Unknown => (0.10, 6.0, 70000.0, 0.40),
    };
    let buy = per_gb * capacity_gb as f64 * count as f64;
    let part = Part {
        name: match kind {
            DriveType::Nvme => "M.2 NVMe",
            DriveType::Ssd => "SSD",
            DriveType::Hdd => "HDD",
            _ => "enterprise drive",
        },
        buy_aud: buy,
        resale_aud: buy * resale_factor,
        add_w: add_w_per * count as f64,
        life_hours: life,
        tainted: true,
    };
    (part, buy)
}

/// GPU by name → rough AU used price / resale / power. SYNTHETIC.
pub fn gpu(name: &str) -> Option<Part> {
    let (buy, w) = match name.to_ascii_lowercase().as_str() {
        s if s.contains("tesla p4") => (150.0, 75.0),
        s if s.contains("tesla t4") => (260.0, 70.0),
        s if s.contains("a2000") => (400.0, 70.0),
        s if s.contains("a4000") => (700.0, 140.0),
        s if s.contains("a5000") => (1200.0, 165.0),
        s if s.contains("rtx") && s.contains("4060") => (320.0, 115.0),
        s if s.contains("rtx") && s.contains("3060") => (250.0, 170.0),
        s if s.contains("rtx") && s.contains("3080") => (500.0, 340.0),
        s if s.contains("p40") || s.contains("p100") => (400.0, 250.0),
        s if s.contains("quadro") => (150.0, 80.0),
        s if s.contains("gtx") => (120.0, 170.0),
        _ => return None,
    };
    Some(Part {
        name: "GPU",
        buy_aud: buy,
        resale_aud: buy * 0.5,
        add_w: w,
        life_hours: 50000.0,
        tainted: true,
    })
}

/// Caddies/trays, rails, risers, heatsinks — the missing-part expected-cost items.
pub fn tray(count: u32) -> Part {
    Part {
        name: "caddies/trays",
        buy_aud: 5.0 * count as f64,
        resale_aud: 2.0 * count as f64,
        add_w: 0.0,
        life_hours: 1e9,
        tainted: true,
    }
}
pub fn rails() -> Part {
    Part {
        name: "rails",
        buy_aud: 45.0,
        resale_aud: 25.0,
        add_w: 0.0,
        life_hours: 1e9,
        tainted: true,
    }
}
pub fn heatsink(count: u32) -> Part {
    Part {
        name: "heatsinks",
        buy_aud: 18.0 * count as f64,
        resale_aud: 6.0 * count as f64,
        add_w: 0.0,
        life_hours: 1e9,
        tainted: true,
    }
}

/// Flat expected-cost per missing/faulty part family (the `C_risk = ΣPr·cost` term).
pub struct MissingRisk {
    pub name: &'static str,
    pub prob_missing: f64,
    pub replace_aud: f64,
}
impl MissingRisk {
    pub fn expected(&self) -> f64 {
        self.prob_missing * self.replace_aud
    }
}
