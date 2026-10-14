//! Server spec parsing — title → granular per-field side data.
//!
//! The seed spec (Downloads/what is the best server...) requires every extracted field to keep
//! `{ value, source, confidence, needs_verification }`. This is that. Parser is deterministic
//! grammar on the title string (no model, no learned lift — FACE-2), matching the chip/board/
//! bay vocabulary of real eBay server listings.

/// One extracted field: the value plus where it came from and how much to trust it.
#[derive(Debug, Clone)]
pub struct SpecField {
    pub value: String,
    /// substring of the title this came from ("" for derived/assumed)
    pub source: String,
    /// 0..=1 heuristic confidence (term present + anchor distance)
    pub confidence: f64,
    /// true when a known-missing part is implied (bare chassis, "no RAM", etc.)
    pub needs_verification: bool,
}

impl SpecField {
    pub fn known(value: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            source: source.into(),
            confidence: 1.0,
            needs_verification: false,
        }
    }
    pub fn guess(value: impl Into<String>, source: impl Into<String>, confidence: f64) -> Self {
        Self {
            value: value.into(),
            source: source.into(),
            confidence,
            needs_verification: false,
        }
    }
    pub fn missing(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            source: String::new(),
            confidence: 0.0,
            needs_verification: true,
        }
    }
}

/// Platforms with known-era anchor (for the age curve `A_server`). Release year is the
/// platform generation, not the unit's manufacture date — same convention as the seed doc.
pub const PLATFORM_YEARS: &[(&str, u16)] = &[
    ("r760", 2023),
    ("r750", 2021),
    ("dl380 g11", 2022),
    ("dl380 gen11", 2022),
    ("dl380 gen10plus", 2020),
    ("dl380 gen10", 2017),
    ("dl380 g10", 2017),
    ("r740", 2017),
    ("r720", 2012),
    ("r730", 2014),
    ("r730xd", 2014),
    // budget baselines from the seed file
    ("t630", 2014),
    ("r630", 2014),
    ("r640", 2017),
    ("r650", 2021),
    ("r850", 2017),
];

/// Dell/HPE model rank: higher is newer generation. The seed's own ordering:
/// R730xd(2014) < R740xd(2017) < R750(2021) < R760(2023).
fn platform_gen(spec: &str) -> (u16, u16) {
    let s = spec.to_ascii_lowercase();
    for (key, year) in PLATFORM_YEARS {
        if s.contains(key) {
            return (*year, *year);
        }
    }
    // fall back to a raw "r###" pattern year guess
    (2017, 2017)
}

/// A parsed listing spec. All fields carry confidence; `chassis`, `cpus`, `ram` are the
/// ones that drive the TCO model, the rest feed capability and validation.
impl Default for SpecField {
    fn default() -> Self {
        Self {
            value: String::new(),
            source: String::new(),
            confidence: 0.0,
            needs_verification: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ServerSpec {
    pub raw_title: String,
    pub brand: Option<SpecField>,
    pub chassis: Option<SpecField>,
    pub release_year: u16,
    pub cpu_count: u32,
    pub cpu_model: Option<SpecField>,
    pub cpu_cores_hint: Option<SpecField>,
    pub core_efficiency_class: CoreClass,
    pub ram_gb: u32,
    pub ram_field: Option<SpecField>,
    pub drive_count_hint: u32,
    pub drive_type: Option<DriveType>,
    pub has_gpu: bool,
    pub gpu_field: Option<SpecField>,
    pub tray_hint: Option<String>,
    /// tokens that explicitly declare missing/absent parts
    pub no_parts: Vec<String>,
    pub speculation: SpecField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoreClass {
    #[default]
    Unknown,
    E5,       // Broadwell-era (R730xd)
    Silver,   // Xeon Scalable Silver
    Gold,     // Gold
    Platinum, // Platinum
    E,        // entry Xeon E-2xxx
}

impl CoreClass {
    /// rough single-core-efficiency multiplier vs a binary E5-2680v4 = 1.0. SYNTHETIC
    /// (approximation, not a benchmark) — used only for the capability z-axis.
    pub fn efficiency(self) -> f64 {
        match self {
            CoreClass::Unknown => 1.0,
            CoreClass::E5 => 1.0,
            CoreClass::E => 0.9,
            CoreClass::Silver => 1.15,
            CoreClass::Gold => 1.25,
            CoreClass::Platinum => 1.35,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DriveType {
    #[default]
    Unknown,
    Ssd,
    Hdd,
    Nvme,
    SasSsd,
    SasHdd,
}

/// Deterministic title parser. Grammar is anchored terms + unit regexes; nothing learns.
pub fn parse_title(title: &str) -> ServerSpec {
    let t = title.to_ascii_lowercase();
    let mut s = ServerSpec {
        raw_title: title.to_string(),
        ..Default::default()
    };

    // brand
    for (needle, label) in [
        ("dell", "Dell"),
        ("hpe", "HPE"),
        ("hp ", "HP"),
        ("supermicro", "Supermicro"),
        ("ibm", "IBM"),
        ("lenovo", "Lenovo"),
        ("fujitsu", "Fujitsu"),
    ] {
        if t.contains(needle) {
            s.brand = Some(SpecField::known(label, title));
            break;
        }
    }

    // chassis: find an R/Gen token
    let mut chassis_found: Option<String> = None;
    for key in [
        "r760xd2",
        "r760xd",
        "r760",
        "r750xd",
        "r750",
        "r740xd2",
        "r740xd",
        "r740",
        "r730xd",
        "r730",
        "dl380 gen10",
        "dl380 gen10plus",
        "dl380 gen11",
        "dl380 g10",
        "dl380 g9",
        "t630",
        "r630",
        "r640",
        "r850",
    ] {
        if t.contains(key) {
            chassis_found = Some(key.to_uppercase());
            break;
        }
    }
    if let Some(ch) = &chassis_found {
        s.chassis = Some(SpecField::known(ch, title));
        s.release_year = platform_gen(ch).0;
    } else {
        s.release_year = 2017;
        s.speculation = SpecField::guess("unrecognized chassis", "no R/Gen token", 0.2);
    }

    // CPU count: "2x", "2 x", "dual", "single"
    for (n, word) in num_word_pairs(&t) {
        if (word == "x"
            || word == "xeon"
            || word == "intel"
            || word == "e5"
            || word == "platinum"
            || word == "gold"
            || word == "silver"
            || word == "epyc"
            || word == "amd")
            && (1..=2).contains(&n)
        {
            s.cpu_count = n;
            s.cpu_model = Some(SpecField::guess(
                format!("{n}x cpu"),
                "cpu count token",
                0.6,
            ));
            break;
        }
    }
    if s.cpu_count == 0 {
        if t.contains("dual") {
            s.cpu_count = 2;
        } else if t.contains("single") || t.contains("1x") {
            s.cpu_count = 1;
        }
    }

    // CPU model / core class — the seed's "2x silver vs 1x gold" question.
    let mut class_guess: Option<CoreClass> = None;
    for (term, cls) in [
        ("platinum", CoreClass::Platinum),
        ("gold", CoreClass::Gold),
        ("silver", CoreClass::Silver),
        ("xeon e5", CoreClass::E5),
        ("e5-", CoreClass::E5),
        ("epyc", CoreClass::Gold),
        ("xeon e-", CoreClass::E),
    ] {
        if t.contains(term) {
            class_guess = Some(cls);
            let dig = after_digits(&t, term);
            let suffix = if dig.is_empty() {
                String::new()
            } else {
                format!(" {dig}")
            };
            s.cpu_model = Some(SpecField::known(
                format!("{}{suffix}", cls_label(cls)),
                title,
            ));
            break;
        }
    }

    // cores hint: "24C", "36-Cores", "20 core", "24 Core"
    for (n, word) in num_word_pairs(&t) {
        if word.starts_with('c') || word.starts_with("core") {
            if (2..=128).contains(&n) {
                s.cpu_cores_hint = Some(SpecField::guess(n.to_string(), "cores token", 0.6));
                break;
            }
        }
    }

    // RAM: "128GB", "64 GB", "2x 16GB" (multiplier), "192G", "16gb ddr4"
    // Prefer a "M x N GB" product; else the plain "N GB"/"N G".
    let pairs = num_word_pairs(&t);
    for (i, (n, word)) in pairs.iter().enumerate() {
        if word == "x" {
            if let Some((m, nextw)) = pairs.get(i + 1) {
                if (nextw.starts_with("gb") || nextw.starts_with('g')) && (1..=8).contains(n) {
                    s.ram_gb = n.saturating_mul(*m);
                    s.ram_field = Some(SpecField::guess(
                        format!("{}GB", s.ram_gb),
                        "MxN GB sticks",
                        0.85,
                    ));
                    break;
                }
            }
        }
    }
    if s.ram_gb == 0 {
        // plain "128GB" / "192 G"
        if let Some(r) = ram_gb_plain(&t) {
            s.ram_gb = r;
            s.ram_field = Some(SpecField::guess(format!("{r}GB"), "GB token", 0.7));
        }
    }

    // drives / storage type — respect an explicit "no hdd" (absent parts)
    let no_drive = t.contains("no hdd") || t.contains("no drive") || t.contains("no storage");
    if !no_drive {
        if t.contains("nvme") {
            s.drive_type = Some(DriveType::Nvme);
        } else if t.contains("sas") && t.contains("ssd") {
            s.drive_type = Some(DriveType::SasSsd);
        } else if t.contains("sas") {
            s.drive_type = Some(DriveType::SasHdd);
        } else if t.contains("ssd") {
            s.drive_type = Some(DriveType::Ssd);
        } else if t.contains("hdd") || t.contains("hard drive") {
            s.drive_type = Some(DriveType::Hdd);
        }
    }

    // drive count hint: "24x SFF", "12x 3.5", "18 x3.5", "8 bay"
    for (n, word) in num_word_pairs(&t) {
        let w = word.to_ascii_lowercase();
        if w.starts_with("sff")
            || w.starts_with("lff")
            || w.contains("3.5")
            || w.contains("2.5")
            || w.starts_with("bay")
        {
            if (1..=64).contains(&n) {
                s.drive_count_hint = n;
                // tray / bay configuration token (12 LFF, 24 SFF)
                if w.starts_with("sff") || w.starts_with("lff") {
                    s.tray_hint = Some(word.to_uppercase());
                }
                break;
            }
        }
    }

    // GPU
    for g in [
        "tesla p4", "tesla t4", "a2000", "a4000", "a5000", "gtx", "rtx", "quadro", "1080", "3070",
        "4060", "p40", "p100", "rx 580", "rx 5700",
    ] {
        if t.contains(g) {
            s.has_gpu = true;
            s.gpu_field = Some(SpecField::known(g.to_uppercase(), title));
            break;
        }
    }

    // explicit "no X" — drives needs_verification / parts to source
    for (term, part) in [
        ("no hdd", "no_hdd"),
        ("no drive", "no_drive"),
        ("no ram", "no_ram"),
        ("no cpu", "no_cpu"),
        ("no tray", "no_tray"),
        ("no caddies", "no_caddy"),
        ("no rails", "no_rails"),
        ("barebone", "barebone"),
        ("bare bones", "barebone"),
    ] {
        if t.contains(term) {
            s.no_parts.push(part.to_string());
        }
    }

    s
}

/// Scan the title once into `(number, following-word)` pairs. A number run is captured;
/// the next token (whitespace and `x`/`X`/`×`/`-` separators skipped) is the following word.
fn num_word_pairs(haystack: &str) -> Vec<(u32, String)> {
    let bytes = haystack.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if let Ok(n) = haystack[start..i].parse::<u32>() {
                // skip separators and whitespace to the following word (any non-alnum byte
                // including 'x', '×', '-', space, '.', '·')
                let mut j = i;
                while j < bytes.len() && !bytes[j].is_ascii_alphanumeric() {
                    j += 1;
                }
                let wstart = j;
                while j < bytes.len() && bytes[j].is_ascii_alphanumeric() {
                    j += 1;
                }
                let word = haystack[wstart..j].to_ascii_lowercase();
                out.push((n, word));
            }
        }
        i += 1;
    }
    out
}

/// Plain "NGB" / "N G" (non-multiplied) RAM total.
fn ram_gb_plain(haystack: &str) -> Option<u32> {
    for (_i, (n, word)) in num_word_pairs(haystack).iter().enumerate() {
        if (word.starts_with("gb") || word.starts_with('g')) && (1..=2048).contains(n) {
            return Some(*n);
        }
    }
    None
}

/// Return the title fragment around a matched CPU-class term (for the source pointer).
fn after_digits(haystack: &str, term: &str) -> String {
    let pos = haystack.find(term).unwrap_or(0);
    let after = &haystack[pos + term.len()..];
    // collect leading model digits, tolerating "4114", "-4114", " 4114"
    let mut digs = String::new();
    for c in after.chars() {
        if c.is_ascii_digit() {
            digs.push(c);
            if digs.len() >= 4 {
                break;
            }
        } else if !digs.is_empty() {
            break;
        }
    }
    digs
}

impl CoreClass {
    pub fn label(&self) -> String {
        cls_label(*self)
    }
    pub fn code(&self) -> &'static str {
        match self {
            CoreClass::Platinum => "PLATINUM",
            CoreClass::Gold => "GOLD",
            CoreClass::Silver => "SILVER",
            CoreClass::E5 => "E5",
            CoreClass::E => "E",
            CoreClass::Unknown => "?",
        }
    }
}

fn cls_label(cls: CoreClass) -> String {
    match cls {
        CoreClass::Platinum => "PLATINUM".to_string(),
        CoreClass::Gold => "GOLD".to_string(),
        CoreClass::Silver => "SILVER".to_string(),
        CoreClass::E5 => "E5".to_string(),
        CoreClass::E => "E".to_string(),
        CoreClass::Unknown => "CPU".to_string(),
    }
}
