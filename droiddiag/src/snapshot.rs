//! État d'un téléphone. Se lit et s'écrit en texte : un relevé peut être étudié sans le téléphone.
use crate::lang::fr_en;
use crate::tr;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Snapshot {
    pub props: BTreeMap<String, String>,
    pub system: BTreeSet<String>,
    pub disabled: BTreeSet<String>,
    /// Applis système retirées pour l'utilisateur, toujours présentes dans le système.
    pub removed: BTreeSet<String>,
    /// Applis ordinaires → origine de l'installation (None si inconnue).
    pub user: BTreeMap<String, Option<String>>,
    /// Applis en service : (rôle, paquet).
    pub roles: Vec<(String, String)>,
    /// Ce qui n'a pas pu être lu.
    pub gaps: Vec<String>,
}

pub const SECTIONS: [&str; 6] = ["SYSTEME", "DESACTIVEES", "INSTALLEES", "RETIREES", "EN SERVICE", "MANQUES"];

impl Snapshot {
    pub fn prop(&self, name: &str) -> &str {
        self.props.get(name).map(String::as_str).filter(|s| !s.is_empty()).unwrap_or(fr_en("inconnu", "unknown"))
    }

    /// Nom de code, utilisable dans un nom de fichier.
    pub fn device(&self) -> String {
        clean(self.props.get("ro.product.device").map(String::as_str).filter(|s| !s.is_empty()).unwrap_or("inconnu"))
    }

    /// Nom commercial si connu, sinon marque et modèle annoncés par le téléphone.
    pub fn model(&self) -> String {
        match self.prop("ro.product.device") {
            "ruby" => "Redmi Note 12 Pro 5G".into(),
            "joyeuse" => "Redmi Note 9 Pro".into(),
            "angelica" => "Redmi 9C".into(),
            _ => self.prop("ro.product.model").into(),
        }
    }

    pub fn installed(&self, p: &str) -> bool {
        self.system.contains(p) || self.user.contains_key(p)
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for (k, v) in &self.props {
            let _ = writeln!(s, "{k} = {v}");
        }
        let list = |s: &mut String, title: &str, l: &BTreeSet<String>| {
            let _ = writeln!(s, "\n== {title} ==");
            for p in l {
                let _ = writeln!(s, "package:{p}");
            }
        };
        list(&mut s, SECTIONS[0], &self.system);
        list(&mut s, SECTIONS[1], &self.disabled);
        let _ = writeln!(s, "\n== {} ==", SECTIONS[2]);
        for (p, o) in &self.user {
            let _ = writeln!(s, "package:{p}  installer={}", o.as_deref().unwrap_or("null"));
        }
        list(&mut s, SECTIONS[3], &self.removed);
        let _ = writeln!(s, "\n== {} ==", SECTIONS[4]);
        for (r, p) in &self.roles {
            let _ = writeln!(s, "{r} : {p}");
        }
        let _ = writeln!(s, "\n== {} ==", SECTIONS[5]);
        for g in &self.gaps {
            let _ = writeln!(s, "{g}");
        }
        s
    }

    pub fn parse(text: &str) -> Result<Snapshot, String> {
        let mut r = Snapshot::default();
        let mut sect = "";
        let mut seen = BTreeSet::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(t) = line.strip_prefix("== ") {
                let t = t.trim_end_matches('=').trim();
                sect = SECTIONS.into_iter().find(|s| *s == t).ok_or(tr!("section inconnue dans le relevé : {t}", "unknown section in the saved state: {t}"))?;
                seen.insert(sect);
                continue;
            }
            let pkg = line.strip_prefix("package:").and_then(|p| p.split_whitespace().next());
            match (sect, pkg) {
                ("", _) => {
                    if let Some((k, v)) = line.split_once('=') {
                        r.props.insert(k.trim().into(), v.trim().into());
                    }
                }
                ("SYSTEME", Some(p)) => drop(r.system.insert(p.into())),
                ("DESACTIVEES", Some(p)) => drop(r.disabled.insert(p.into())),
                ("RETIREES", Some(p)) => drop(r.removed.insert(p.into())),
                ("INSTALLEES", Some(p)) => drop(r.user.insert(p.into(), installer(line))),
                ("EN SERVICE", None) => {
                    if let Some((role, p)) = line.split_once(" : ") {
                        r.roles.push((role.into(), p.into()));
                    }
                }
                ("MANQUES", None) => r.gaps.push(line.into()),
                _ => return Err(tr!("ligne inattendue dans le relevé : {line}", "unexpected line in the saved state: {line}")),
            }
        }
        if r.system.is_empty() {
            return Err(fr_en("aucune appli système trouvée : relevé vide ou incomplet", "no system app found: empty or incomplete saved state").into());
        }
        if !seen.contains(SECTIONS[4]) {
            r.gaps.push(fr_en("relevé ancien : clavier, lanceur et autres applis en service inconnus", "old saved state: keyboard, launcher and other apps in use are unknown").into());
        }
        Ok(r)
    }
}

/// Origine donnée par `pm list packages -i` (« null » = inconnue).
pub fn installer(line: &str) -> Option<String> {
    line.split_whitespace().find_map(|w| w.strip_prefix("installer=")).filter(|o| *o != "null").map(String::from)
}

/// Ne garde que des caractères sûrs dans un nom de fichier.
pub fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// UTF-8 (avec ou sans BOM), ou l'UTF-16 que PowerShell 5 écrit avec `>`.
pub fn decode(bytes: &[u8]) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let u: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16(&u).map_err(|_| fr_en("texte UTF-16 illisible", "unreadable UTF-16 text").into());
    }
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(b.to_vec()).map_err(|_| fr_en("ce fichier n'est pas du texte UTF-8", "this file is not UTF-8 text").into())
}
