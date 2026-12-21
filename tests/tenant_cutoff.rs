#[path = "../tenant_cutoff.rs"]
mod tenant_cutoff;
use tenant_cutoff::{INVENTORY, check};

// Complete unverified rows in memory only. This is a positive control, never release evidence.
fn fixture() -> String {
    INVENTORY
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut cols: Vec<_> = line.split('\t').collect();
            cols[5] = cols[2];
            cols[6] = "acdd227148f7a888d0f1930293979f9ab10bbb6600abc3bb33ae1ccd43219faa";
            cols.join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn checked_in_inventory_tracks_the_running_release() {
    check(env!("CARGO_PKG_VERSION"), INVENTORY).unwrap();
    if INVENTORY.contains("\tpending") {
        assert!(check("0.12.0", INVENTORY).is_err());
    }
}

#[test]
fn version_boundary_blocks_an_unverified_deployment() {
    let current = fixture();
    let pending = current
        .lines()
        .enumerate()
        .map(|(i, row)| {
            if i == 0 {
                format!("{}\tpending\tpending", row.rsplitn(3, '\t').last().unwrap())
            } else {
                row.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    check("0.11.99", &pending).unwrap();
    for release in ["0.12.0-rc.1", "0.12.0", "1.0.0"] {
        check(release, &current).unwrap();
        assert!(check(release, &pending).is_err());
    }
}

#[test]
fn one_stale_pi_installation_holds_the_cutoff() {
    let current = fixture();
    let pi = current
        .lines()
        .find(|row| row.starts_with("pi-provider\t"))
        .unwrap();
    let prefix = pi.rsplitn(3, '\t').last().unwrap();
    let stale = current.replace(pi, &format!("{prefix}\tstale\tpending"));
    check("0.11.99", &stale).unwrap();
    assert!(check("0.12.0", &stale).unwrap_err().contains("pi-provider"));
}

#[test]
fn both_telos_account_readers_need_their_own_receipt_at_cutoff() {
    let current = fixture();
    for (id, route) in [
        ("telos-static-chat", "/v1/chat/completions"),
        ("telos-static-usage", "/v1/usage"),
    ] {
        let row = current.lines().find(|row| row.starts_with(id)).unwrap();
        assert_eq!(row.split('\t').nth(1), Some(route));
        let prefix = row.rsplitn(3, '\t').last().unwrap();
        let pending = current.replace(row, &format!("{prefix}\tpending\tpending"));
        check("0.11.99", &pending).unwrap();
        for version in ["0.12.0-rc.1", "0.12.0"] {
            assert!(check(version, &pending).unwrap_err().contains(id));
        }
    }
}

#[test]
fn known_callers_cannot_be_stale_missing_duplicated_or_incompatible() {
    let current = fixture();
    for row in current.lines() {
        let mut fields: Vec<_> = row.split('\t').collect();
        let id = fields[0];
        for (col, bad) in [
            (1, "unknown-route"),
            (5, "0.0.0"),
            (5, "unknown"),
            (6, "pending"),
            (3, "x-ptyktos-tenant"),
        ] {
            let original = fields[col];
            fields[col] = bad;
            let broken = current.replace(row, &fields.join("\t"));
            if col == 5 && bad == "0.0.0" {
                check("0.11.99", &broken).unwrap();
            }
            assert!(check("0.12.0", &broken).unwrap_err().contains(id));
            fields[col] = original;
        }
        let omitted = current
            .lines()
            .filter(|line| *line != row)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(check("0.12.0", &omitted).unwrap_err().contains(id));
        assert!(check("0.12.0", &format!("{current}\n{row}")).is_err());
    }
    assert!(check("invalid", &current).is_err());
}
