//! Installation d'APK par lot : comparaison avec le téléphone, puis pose, une appli à la fois.
//!
//! `adb install` ne passe pas par la vérification des développeurs de Google.
use crate::lang::fr_en;
use crate::tr;
use crate::action::{Event, Kind, Op, Outcome, explain};
use crate::adb::Phone;
use crate::apk;
use crate::pack::{self, App};
use crate::snapshot::Snapshot;
use crate::store::{self, Folder};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Sélection enregistrée dans le dossier d'APK, pour la rejouer sur un autre téléphone.
pub const LIST: &str = "droiddiag-liste.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    New,
    Update,
    Same,
    Older,
    /// Déjà là, version illisible.
    Unknown,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Change::New => fr_en("nouvelle", "new"),
            Change::Update => fr_en("mise à jour", "update"),
            Change::Same => fr_en("déjà à jour", "up to date"),
            Change::Older => fr_en("plus ancienne", "older"),
            Change::Unknown => fr_en("déjà installée", "already installed"),
        }
    }
}

/// Une appli du dossier, comparée à ce que le téléphone a déjà.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub app: App,
    pub change: Change,
    /// Version en place.
    pub now: String,
    /// Ce qu'il faut savoir avant de l'installer. L'outil prévient, l'utilisateur décide.
    pub notes: Vec<String>,
}

impl Candidate {
    pub fn pkg(&self) -> &str {
        &self.app.base().pkg
    }

    /// « 1.7.3 → 1.7.4 »
    pub fn versions(&self) -> String {
        let v = &self.app.base().version;
        let v = if v.is_empty() { format!("n° {}", self.app.base().code) } else { v.clone() };
        if self.now.is_empty() || self.change == Change::Same { v } else { format!("{} → {v}", self.now) }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Found {
    pub list: Vec<Candidate>,
    pub skipped: Vec<(PathBuf, String)>,
    /// Sélection enregistrée dans ce dossier, s'il y en a une.
    pub chosen: Option<BTreeSet<String>>,
}

impl Found {
    /// Applis de la sélection enregistrée dont l'APK n'est pas dans le dossier.
    pub fn missing(&self) -> Vec<&str> {
        self.chosen.iter().flatten().map(String::as_str).filter(|p| !self.list.iter().any(|c| c.pkg() == *p)).collect()
    }
}

/// Lit les APK d'un fichier ou d'un dossier, et les compare au téléphone. Ne modifie rien.
pub fn look(phone: &Phone, snap: &Snapshot, path: &Path, on: &mut dyn FnMut(&str)) -> Result<Found, String> {
    let s = pack::scan(path, on)?;
    let sdk = phone.shell(&["getprop", "ro.build.version.sdk"])?.trim().parse().unwrap_or(0);
    let abis: Vec<String> = phone.shell(&["getprop", "ro.product.cpu.abilist"])?.trim().split(',').filter(|a| !a.is_empty()).map(String::from).collect();
    // à l'instant : la lecture affichée peut dater
    let here = phone.names(&[])?;
    let (n, mut list) = (s.apps.len(), Vec::new());
    for (k, mut app) in s.apps.into_iter().enumerate() {
        on(&tr!("comparaison avec le téléphone : {} sur {n}", "comparing with the phone: {} of {n}", k + 1));
        let fits = |a: &pack::Apk| a.abis.is_empty() || abis.is_empty() || a.abis.iter().any(|x| abis.contains(x));
        // morceau prévu pour un autre processeur : inutile ici
        let mut parts = std::mem::take(&mut app.parts);
        let native = parts.iter().any(|p| !p.abis.is_empty());
        let runs = !native || parts.iter().any(|p| !p.abis.is_empty() && fits(p));
        let mut first = true;
        parts.retain(|p| std::mem::take(&mut first) || fits(p));
        app.parts = parts;
        let known = installed(phone, &app.base().pkg);
        list.push(compare(app, known, &here, snap, sdk, runs));
    }
    let chosen = if path.is_dir() { read_list(path)? } else { None };
    Ok(Found { list, skipped: s.skipped, chosen })
}

/// Ce que `dumpsys package` dit d'une appli.
#[derive(Debug, Default, Clone, PartialEq)]
struct Installed {
    code: Option<u64>,
    version: String,
    signers: Vec<u32>,
}

/// None : le téléphone ne la connaît pas. Une appli retirée en gardant ses données est connue.
fn installed(phone: &Phone, pkg: &str) -> Option<Installed> {
    parse_dump(&phone.shell_text(&["dumpsys", "package", pkg]).ok()?, pkg)
}

fn parse_dump(out: &str, pkg: &str) -> Option<Installed> {
    let start = format!("Package [{pkg}] (");
    let mut i = Installed::default();
    let mut lines = out.lines().map(str::trim).skip_while(|l| !l.starts_with(&start));
    lines.next()?;
    let hex = |s: &str| -> Vec<u32> { s.split(',').filter_map(|w| u32::from_str_radix(w.split_whitespace().next()?, 16).ok()).collect() };
    for l in lines.take_while(|l| !l.starts_with("Package [")) {
        if let Some(v) = l.strip_prefix("versionCode=").filter(|_| i.code.is_none()) {
            i.code = v.split_whitespace().next().and_then(|n| n.parse().ok());
        } else if let Some(v) = l.strip_prefix("versionName=").filter(|_| i.version.is_empty()) {
            i.version = v.into();
        } else if l.starts_with("signatures=PackageSignatures{") && i.signers.is_empty() {
            // « signatures:[a1b2c3d4], past signatures:[…] »
            for part in l.split("signatures:[").skip(1) {
                i.signers.extend(hex(part.split(']').next().unwrap_or_default()));
            }
        }
    }
    Some(i)
}

fn compare(app: App, known: Option<Installed>, here: &BTreeSet<String>, snap: &Snapshot, sdk: u32, runs: bool) -> Candidate {
    let b = app.base();
    let there = here.contains(&b.pkg);
    let mut notes = Vec::new();
    let change = match known.as_ref().and_then(|k| k.code) {
        _ if !there => Change::New,
        None => Change::Unknown,
        Some(c) if c < b.code => Change::Update,
        Some(c) if c == b.code => Change::Same,
        Some(_) => Change::Older,
    };
    if change == Change::Older {
        notes.push(fr_en("Version plus ancienne que celle en place : Android refusera, sauf à retirer d'abord l'appli avec ses données.", "Older than the installed version: Android will refuse, unless you first remove the app along with its data.").into());
    }
    if let Some(k) = &known {
        let mine: Vec<u32> = app.parts.iter().flat_map(|p| p.android_hashes()).collect();
        if k.signers.is_empty() {
            notes.push(fr_en("Signature en place illisible : impossible de la comparer.", "Signature of the installed app unreadable: it cannot be compared.").into());
        } else if !k.signers.iter().any(|s| mine.contains(s)) {
            let what = if there { fr_en("celle de l'appli en place", "the one of the installed app") } else { fr_en("celle des données gardées de l'ancienne appli", "the one of the data kept from the former app") };
            notes.push(tr!("Signature différente de {what} : elle ne vient pas de la même source. Android refusera, sauf à retirer d'abord l'appli avec ses données.", "Signature differs from {what}: it does not come from the same source. Android will refuse, unless you first remove the app along with its data."));
        }
    }
    let p = b.certs.first();
    if app.parts.iter().any(|x| x.certs.first() != p) {
        notes.push(fr_en("Les morceaux n'ont pas tous la même signature : Android refusera.", "The parts do not all have the same signature: Android will refuse.").into());
    }
    if sdk > 0 && b.min_sdk > sdk {
        notes.push(fr_en("Demande un Android plus récent que celui de ce téléphone.", "Needs a newer Android than this phone has.").into());
    }
    if !runs {
        notes.push(fr_en("Pas prévue pour le processeur de ce téléphone.", "Not made for this phone's processor.").into());
    }
    if b.target_sdk < 24 {
        notes.push(fr_en("Appli conçue pour un Android ancien (avant la version 7) : elle échappe à des protections récentes. Un Android récent peut la bloquer ; l'installation passera outre.", "Made for an old Android (before version 7): it escapes recent protections. A recent Android may block it; the installation will override that.").into());
    }
    if there && snap.disabled.contains(&b.pkg) {
        notes.push(fr_en("Désactivée sur ce téléphone : elle le restera.", "Disabled on this phone: it will stay disabled.").into());
    }
    let now = known.filter(|_| there).map(|k| k.version).unwrap_or_default();
    Candidate { app, change, now, notes }
}

/// Installe ces applis. Une erreur avant la première ne modifie rien.
pub fn apply(phone: &Phone, snap: &Snapshot, folder: &Folder, list: &[Candidate], stop: &AtomicBool, on: &mut dyn FnMut(Event)) -> Result<Outcome, String> {
    let when = phone.clock()?;
    let before = phone.names(&[])?;
    folder.save_snapshot(&when, snap)?;
    let (journal, mut h) = folder.new_journal(&when)?;
    let mut note = |l: String| writeln!(h, "{l}").and_then(|_| h.sync_data()).map_err(|e| tr!("journal impossible à écrire, arrêt : {e}", "cannot write the journal, stopping: {e}"));
    note(format!("droiddiag {}\nserial {}\ndevice {}", crate::VERSION, phone.serial, snap.device()))?;
    let mut out = Outcome { journal, ..Default::default() };
    for (n, c) in list.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            out.stopped = Some(fr_en("arrêt demandé", "stop requested").into());
            break;
        }
        let (pkg, b) = (c.pkg(), c.app.base());
        let op = Op::new(Kind::Install, pkg);
        on(Event::Start { n: n + 1, total: list.len(), op: &op });
        on(Event::Step(fr_en("installation… Regarde l'écran du téléphone : il peut demander d'accepter.", "installing… Watch the phone's screen: it may ask you to accept.")));
        // seule une appli qui n'était pas là pourra être annulée
        let word = if before.contains(pkg) { "update" } else { "install" };
        if let Err(e) = note(format!("try {word} {pkg}")) {
            on(Event::End { op: &op, result: Err(e.clone()) });
            out.stopped = Some(e);
            break;
        }
        let answer = apk::put(phone, &c.app.files());
        // on croit l'état réel, pas la réponse
        let there = match phone.names(&[pkg]) {
            Ok(l) => l.contains(pkg),
            Err(e) => {
                on(Event::End { op: &op, result: Err(e.clone()) });
                out.stopped = Some(tr!("téléphone perdu pendant {pkg} : {e}", "phone lost during {pkg}: {e}"));
                break;
            }
        };
        let code = installed(phone, pkg).and_then(|i| i.code);
        let result = match answer {
            Ok(_) if there && code.is_none_or(|c| c == b.code) => Ok(()),
            Ok(t) => Err(tr!("le téléphone dit oui, mais l'appli n'est pas à cette version ({})", "the phone says yes, but the app is not at this version ({})", t.split_whitespace().collect::<Vec<_>>().join(" "))),
            Err(e) => Err(explain(&e)),
        };
        let line = match &result {
            Ok(()) => format!("ok {word} {pkg} {}", b.code),
            Err(e) => format!("no {word} {pkg} {e}"),
        };
        let written = note(line);
        on(Event::End { op: &op, result: result.clone() });
        match result {
            Ok(()) => out.done.push(op),
            Err(e) => out.refused.push((op, e)),
        }
        if let Err(e) = written {
            out.stopped = Some(e);
            break;
        }
    }
    Ok(out)
}

/// Refusée parce que ce téléphone interdit l'installation par câble : reste l'installation à la main.
pub fn cable_refused(why: &str) -> bool {
    why.contains("INSTALL_FAILED_USER_RESTRICTED")
}

/// Une appli par ligne ; ce qui suit son nom, et les lignes en « # », sont ignorés.
fn read_list(dir: &Path) -> Result<Option<BTreeSet<String>>, String> {
    let f = dir.join(LIST);
    if !f.is_file() {
        return Ok(None);
    }
    let t = store::read(&f)?;
    Ok(Some(t.lines().filter_map(|l| l.split_whitespace().next()).filter(|w| !w.starts_with('#')).map(String::from).collect()))
}

/// Enregistre la sélection dans le dossier d'APK. `versions` : pour mémoire, à côté du nom.
pub fn save_list(dir: &Path, versions: &BTreeMap<&str, String>) -> Result<PathBuf, String> {
    let mut t = String::from(fr_en("# Applis à installer, choisies dans droiddiag. Une par ligne ; la version est là pour mémoire.\n", "# Apps to install, chosen in droiddiag. One per line; the version is only a reminder.\n"));
    for (p, v) in versions {
        t += &format!("{p}  {v}\n");
    }
    let (f, tmp) = (dir.join(LIST), dir.join("droiddiag-liste.tmp"));
    let _ = std::fs::remove_file(&tmp);
    store::write_new(&tmp, &t).and_then(|_| std::fs::rename(&tmp, &f)).map_err(|e| tr!("écriture de {} impossible : {e}", "cannot write {}: {e}", f.display()))?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dumpsys() {
        let t = "Activity Resolver Table:\n  x\nPackages:\n  Package [a.b.c] (1f2e):\n    versionCode=9 minSdk=1\n  Package [a.b] (77aa):\n    appId=10\n    versionCode=42 minSdk=21 targetSdk=34\n    versionName=1.2 beta\n    signatures=PackageSignatures{5d2f0a version:3, signatures:[8f1a2b3c], past signatures:[11 flags: 17, 8f1a2b3c flags: 17]}\nHidden system packages:\n  Package [a.b] (99):\n    versionCode=7\n    versionName=0.1\n";
        let i = parse_dump(t, "a.b").unwrap();
        assert_eq!((i.code, i.version.as_str(), i.signers), (Some(42), "1.2 beta", vec![0x8f1a2b3c, 0x11, 0x8f1a2b3c]));
        assert_eq!(parse_dump("Unable to find package: a.b", "a.b"), None);
    }
}
