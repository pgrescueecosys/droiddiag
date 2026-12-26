//! Avis sur un paquet : règles en dur, puis avis en français, puis liste UAD-NG.
use crate::lang::{english, fr_en};
use crate::tr;
use serde::Deserialize;
use std::collections::HashMap;

const UAD: &str = include_str!("../data/uad_lists.json");
const FR: &str = include_str!("../data/avis_fr.txt");
/// Les mêmes raisons en anglais : `paquet|raison`.
const EN: &str = include_str!("../data/avis_en.txt");

/// Jamais proposés, quoi que dise la liste. Seul l'utilisateur peut les déverrouiller,
/// un par un (voir `Risk::Danger`).
const NEVER: &[&str] = &[
    "android",
    "com.android.settings",
    "com.android.systemui",
    "com.android.phone",
    "com.android.server.telecom",
    "com.android.providers.telephony",
    "com.android.providers.settings",
    "com.android.incallui",
    "com.android.shell",
    "com.android.updater",
    "com.google.android.gms",
    "com.google.android.gsf",
    "com.google.android.dialer",
    "com.google.android.webview",
    "com.google.android.permissioncontroller",
    "com.google.android.packageinstaller",
    "com.google.android.inputmethod.latin",
    // Xiaomi : lanceur, et paquets à risque de boucle au démarrage selon le modèle
    "com.miui.home",
    "com.miui.securitycenter",
    "com.miui.securitycore",
    "com.miui.securityadd",
    "com.xiaomi.finddevice",
    "com.miui.powerkeeper",
    "com.miui.packageinstaller",
    "com.miui.global.packageinstaller",
];

#[derive(Debug, Deserialize)]
struct Entry {
    description: String,
    removal: String,
}

/// Ce que l'on pense d'un paquet, sans tenir compte du téléphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Publicité, pistage, opérateurs.
    First,
    /// Services et applis rarement utiles.
    Second,
    /// Retirable, mais peut servir.
    Choice,
    /// Retirable d'après UAD-NG, pas encore vérifié par nous.
    Uad,
    /// Gain nul ou effet mal connu.
    Leave,
    /// Banque, paiement, identité.
    Protected,
    /// Utile au système.
    System,
    /// Intouchable.
    Never,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Advice {
    pub verdict: Verdict,
    pub why: String,
    /// Avis d'origine et texte complet d'UAD-NG (en anglais).
    pub uad: Option<(String, String)>,
}

pub struct Rules {
    uad: HashMap<String, Entry>,
    fr: HashMap<&'static str, (Verdict, &'static str)>,
    en: HashMap<&'static str, &'static str>,
    /// Date de la liste UAD-NG (AAAAMMJJ).
    pub date: String,
}

impl Rules {
    pub fn builtin() -> Rules {
        // Données du programme : leur validité est vérifiée par les tests.
        Rules::with_list(UAD, crate::uad::BUILTIN).expect("liste UAD-NG intégrée")
    }

    /// Avec une autre liste UAD-NG que celle du programme.
    pub fn with_list(json: &str, date: &str) -> Result<Rules, String> {
        let uad = serde_json::from_str(json).map_err(|e| tr!("liste UAD-NG illisible : {e}", "unreadable UAD-NG list: {e}"))?;
        let mut fr = HashMap::new();
        for l in FR.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let bad = || tr!("avis_fr.txt, ligne incorrecte : {l}", "avis_fr.txt, incorrect line: {l}");
            let mut c = l.splitn(3, '|');
            let (Some(p), Some(v), Some(why)) = (c.next(), c.next(), c.next()) else { return Err(bad()) };
            let v = match v {
                "lot1" => Verdict::First,
                "lot2" => Verdict::Second,
                "voir" => Verdict::Choice,
                "laisser" => Verdict::Leave,
                "protege" => Verdict::Protected,
                _ => return Err(bad()),
            };
            fr.insert(p, (v, why));
        }
        let en = EN.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.trim().split_once('|')).collect();
        Ok(Rules { uad, fr, en, date: date.into() })
    }

    pub fn len(&self) -> usize {
        self.uad.len()
    }

    pub fn count_removal(&self, removal: &str) -> usize {
        self.uad.values().filter(|e| e.removal == removal).count()
    }

    pub fn is_empty(&self) -> bool {
        self.uad.is_empty()
    }

    pub fn advice(&self, pkg: &str) -> Advice {
        let e = self.uad.get(pkg);
        let removal = e.map_or("", |e| e.removal.as_str());
        let (verdict, why) = if NEVER.contains(&pkg) {
            (Verdict::Never, fr_en("Indispensable, ou risque de blocage au démarrage.", "Essential, or may keep the phone from starting."))
        } else if removal == "Unsafe" {
            (Verdict::Never, fr_en("Classé dangereux par UAD-NG.", "Rated unsafe by UAD-NG."))
        } else if e.is_some_and(|e| bootloop(&e.description)) {
            (Verdict::Never, fr_en("UAD-NG évoque un blocage au démarrage.", "UAD-NG mentions a boot loop."))
        } else {
            match self.fr.get(pkg) {
                // Une liste plus récente a pu changer d'avis : on ne propose plus.
                Some((Verdict::First | Verdict::Second, _)) if removal != "Recommended" => (Verdict::Leave, fr_en("UAD-NG ne le recommande plus.", "UAD-NG no longer recommends removing it.")),
                Some(&(v, why)) => (v, if english() { self.en.get(pkg).copied().unwrap_or(why) } else { why }),
                None => match removal {
                    "" => (Verdict::Unknown, fr_en("Absent de la liste UAD-NG.", "Not in the UAD-NG list.")),
                    "Recommended" => (Verdict::Uad, fr_en("Retirable d'après UAD-NG, pas encore vérifié par droiddiag.", "Removable according to UAD-NG, not yet reviewed by droiddiag.")),
                    _ => (Verdict::System, fr_en("Utile au système d'après UAD-NG.", "Useful to the system according to UAD-NG.")),
                },
            }
        };
        Advice { verdict, why: why.into(), uad: e.map(|e| (e.removal.clone(), e.description.trim().to_string())) }
    }
}

/// Volontairement large : mieux vaut un paquet intouchable en trop.
fn bootloop(d: &str) -> bool {
    d.to_lowercase().replace(['-', ' ', '\n'], "").contains("bootloop")
}

/// Applis que l'utilisateur veut garder. Une règle par ligne, la dernière gagne :
/// `paquet`, `debut.*` pour tout un éditeur, `!paquet` pour une exception.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Choices {
    rules: Vec<(String, bool)>,
}

impl Choices {
    pub fn parse(text: &str) -> Result<Choices, String> {
        let mut c = Choices::default();
        for l in text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()) {
            let (keep, r) = l.strip_prefix('!').map_or((true, l), |r| (false, r.trim()));
            if !crate::adb::valid(r.strip_suffix('*').unwrap_or(r)) {
                return Err(tr!("fichier de choix, ligne incorrecte : {l}", "choices file, incorrect line: {l}"));
            }
            c.rules.push((r.into(), keep));
        }
        Ok(c)
    }

    pub fn keeps(&self, pkg: &str) -> bool {
        let hit = |r: &str| r.strip_suffix('*').map_or(r == pkg, |start| pkg.starts_with(start));
        self.rules.iter().rev().find(|(r, _)| hit(r)).is_some_and(|(_, k)| *k)
    }

    pub fn set(&mut self, pkg: &str, keep: bool) {
        self.rules.retain(|(r, _)| r != pkg);
        if self.keeps(pkg) != keep {
            self.rules.push((pkg.into(), keep));
        }
    }

    pub fn to_text(&self) -> String {
        let mut s = String::from(fr_en("# Applis à garder. Une par ligne ; « debut.* » pour tout un groupe, « !paquet » pour une exception.\n", "# Apps to keep. One per line; “start.*” for a whole group, “!package” for an exception.\n"));
        for (r, k) in &self.rules {
            s += &format!("{}{r}\n", if *k { "" } else { "!" });
        }
        s
    }
}
