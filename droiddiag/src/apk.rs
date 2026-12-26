//! Copie des APK d'une appli ordinaire, pour pouvoir la remettre après un retrait.
//!
//! Une copie ne compte que complète et identique à celle du téléphone (empreinte SHA-256).
use crate::lang::fr_en;
use crate::tr;
use crate::adb::{Phone, valid};
use crate::store::Folder;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub pkg: String,
    pub dir: PathBuf,
    /// Une appli est souvent en plusieurs morceaux.
    pub files: Vec<(String, String)>,
    pub bytes: u64,
}

const INFO: &str = "copie.txt";

/// Copie l'appli du téléphone vers le dossier de ce téléphone. Rien n'est modifié sur le téléphone.
pub fn copy(phone: &Phone, pkg: &str, folder: &Folder, stop: &AtomicBool, on: &mut dyn FnMut(&str)) -> Result<Saved, String> {
    let out = phone.shell(&["pm", "path", "--user", "0", pkg])?;
    let paths: Vec<&str> = out.lines().filter_map(|l| l.trim().strip_prefix("package:")).collect();
    if paths.is_empty() {
        return Err(fr_en("le téléphone n'indique pas où est l'APK", "the phone does not say where the APK is").into());
    }
    let base = folder.dir.join("apk");
    let tmp = base.join(format!("{pkg}.tmp"));
    if tmp.is_dir() {
        std::fs::remove_dir_all(&tmp).map_err(|e| tr!("ancienne copie incomplète : {e}", "old incomplete copy: {e}"))?;
    }
    std::fs::create_dir_all(&tmp).map_err(|e| tr!("dossier {} : {e}", "folder {}: {e}", tmp.display()))?;
    let r = fetch(phone, &paths, &tmp, stop, on);
    let (files, bytes) = match r {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    let info: String = files.iter().map(|(n, h)| format!("{h} {n}\n")).collect();
    let dir = base.join(pkg);
    let swap = || -> std::io::Result<()> {
        std::fs::write(tmp.join(INFO), info)?;
        if dir.is_dir() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::rename(&tmp, &dir)
    };
    swap().map_err(|e| tr!("rangement de la copie : {e}", "storing the copy: {e}"))?;
    Ok(Saved { pkg: pkg.into(), dir, files, bytes })
}

type Files = (Vec<(String, String)>, u64);

fn fetch(phone: &Phone, paths: &[&str], tmp: &Path, stop: &AtomicBool, on: &mut dyn FnMut(&str)) -> Result<Files, String> {
    let mut sizes = Vec::new();
    for p in paths {
        // le chemin passe par le shell du téléphone : rien d'interprétable
        if !p.starts_with('/') || !plain(p) {
            return Err(tr!("chemin inattendu : {p}", "unexpected path: {p}"));
        }
        let s = phone.shell(&["stat", "-c", "%s", p])?;
        sizes.push(s.trim().parse::<u64>().map_err(|_| tr!("taille illisible : {}", "unreadable size: {}", s.trim()))?);
    }
    let total: u64 = sizes.iter().sum();
    let (mut files, mut done) = (Vec::new(), 0);
    for (p, size) in paths.iter().zip(&sizes) {
        let name = p.rsplit('/').next().unwrap_or_default().to_string();
        if !name.ends_with(".apk") || files.iter().any(|(n, _)| *n == name) {
            return Err(tr!("nom de fichier inattendu : {name}", "unexpected file name: {name}"));
        }
        let to = tmp.join(&name);
        phone.pull(p, &to, &mut |got| {
            on(&tr!("copie de l'APK : {} sur {} Mo", "copying the APK: {} of {} MB", mb(done + got), mb(total)));
            !stop.load(Ordering::Relaxed)
        })?;
        let there = phone.shell_long(&["sha256sum", p])?;
        let there = there.split_whitespace().next().unwrap_or_default().to_lowercase();
        let (here, len) = hash(&to)?;
        if len != *size || here != there {
            return Err(tr!("{name} : copie différente de l'original", "{name}: the copy differs from the original"));
        }
        done += len;
        files.push((name, here));
    }
    Ok((files, total))
}

/// Rien que le shell du téléphone interpréterait.
fn plain(p: &str) -> bool {
    p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=~+".contains(c))
}

pub fn mb(n: u64) -> u64 {
    n.div_ceil(1_000_000)
}

pub(crate) fn hash(f: &Path) -> Result<(String, u64), String> {
    let bad = |e: std::io::Error| tr!("lecture de {} : {e}", "reading {}: {e}", f.display());
    let mut h = Sha256::new();
    let n = std::io::copy(&mut std::fs::File::open(f).map_err(bad)?, &mut h).map_err(bad)?;
    Ok((h.finalize().iter().map(|b| format!("{b:02x}")).collect(), n))
}

/// Copies présentes et au complet (les empreintes sont revérifiées avant de remettre l'appli).
pub fn saved(folder: &Folder) -> Vec<Saved> {
    let mut l: Vec<Saved> = std::fs::read_dir(folder.dir.join("apk")).into_iter().flatten().flatten().filter_map(|e| read(&e.path())).collect();
    l.sort_by(|a, b| a.pkg.cmp(&b.pkg));
    l
}

fn read(dir: &Path) -> Option<Saved> {
    let pkg = dir.file_name()?.to_str().filter(|p| valid(p) && !p.ends_with(".tmp"))?.to_string();
    let info = std::fs::read_to_string(dir.join(INFO)).ok()?;
    let mut s = Saved { pkg, dir: dir.into(), files: Vec::new(), bytes: 0 };
    for l in info.lines() {
        let (h, n) = l.split_once(' ')?;
        if n.contains(['/', '\\']) {
            return None;
        }
        s.bytes += dir.join(n).metadata().ok()?.len();
        s.files.push((n.into(), h.into()));
    }
    (!s.files.is_empty()).then_some(s)
}

/// Réinstalle l'appli depuis sa copie.
pub fn restore(phone: &Phone, s: &Saved) -> Result<String, String> {
    let mut l = Vec::new();
    for (n, h) in &s.files {
        let f = s.dir.join(n);
        if hash(&f)?.0 != *h {
            return Err(tr!("la copie de l'APK est abîmée : {}", "the copy of the APK is damaged: {}", f.display()));
        }
        l.push(f);
    }
    put(phone, &l)
}

/// Installe les morceaux d'une appli.
pub(crate) fn put(phone: &Phone, files: &[PathBuf]) -> Result<String, String> {
    match phone.install(files, &[]) {
        // appli ancienne, refusée à l'installation par Android 14 et plus
        Err(e) if e.contains("INSTALL_FAILED_DEPRECATED_SDK_VERSION") => phone.install(files, &["--bypass-low-target-sdk-block"]),
        r => r,
    }
}

/// Copie déposée sur le téléphone, à installer à la main.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    /// Fichier, ou dossier si l'appli est en plusieurs morceaux, dans « Téléchargements ».
    pub name: String,
    pub parts: usize,
}

impl Sent {
    /// Ce qu'il reste à faire sur le téléphone.
    pub fn todo(&self) -> String {
        let n = &self.name;
        if self.parts == 1 {
            tr!("Sur le téléphone, ouvrir le dossier Téléchargements (Download) et toucher {n}. Android peut demander d'autoriser l'installation. Une fois l'appli installée, ce fichier peut être effacé.", "On the phone, open the Download folder and tap {n}. Android may ask you to allow the installation. Once the app is installed, this file can be deleted.")
        } else {
            tr!("L'appli est en {} morceaux, rangés dans Téléchargements (Download), dossier {n}. Un gestionnaire de fichiers ne sait pas l'installer : il faut une appli faite pour les APK en plusieurs morceaux, ou la reprendre dans son magasin.", "The app is in {} parts, stored in Download, folder {n}. A file manager cannot install it: use an app made for APKs in several parts, or get it again from its store.", self.parts)
        }
    }
}

/// Dépose la copie dans les téléchargements du téléphone, pour l'installer à la main quand il
/// refuse l'installation par câble. Ajoute un fichier, ne touche à rien d'autre.
pub fn send(phone: &Phone, s: &Saved, stop: &AtomicBool, on: &mut dyn FnMut(&str)) -> Result<Sent, String> {
    const DIR: &str = "/sdcard/Download";
    let parts = s.files.len();
    let (name, dir) = if parts == 1 { (format!("droiddiag-{}.apk", s.pkg), DIR.to_string()) } else { (format!("droiddiag-{}", s.pkg), format!("{DIR}/droiddiag-{}", s.pkg)) };
    phone.shell(&["mkdir", "-p", &dir])?;
    for (k, (n, h)) in s.files.iter().enumerate() {
        let from = s.dir.join(n);
        if hash(&from)?.0 != *h {
            return Err(tr!("la copie de l'APK est abîmée : {}", "the copy of the APK is damaged: {}", from.display()));
        }
        // un nom choisi par l'utilisateur peut contenir n'importe quoi
        let part = if plain(n) { n.clone() } else { format!("morceau-{}.apk", k + 1) };
        let to = format!("{dir}/{}", if parts == 1 { &name } else { &part });
        on(&tr!("{} : copie vers le téléphone, fichier {} sur {parts}, {} Mo en tout", "{}: copying to the phone, file {} of {parts}, {} MB in total", s.pkg, k + 1, mb(s.bytes)));
        let r = phone.push(&from, &to, &mut || !stop.load(Ordering::Relaxed)).and_then(|()| {
            let there = phone.shell_long(&["sha256sum", &to])?;
            if there.split_whitespace().next().is_some_and(|x| x.eq_ignore_ascii_case(h)) { Ok(()) } else { Err(tr!("{n} : copie différente de l'original", "{n}: the copy differs from the original")) }
        });
        if let Err(e) = r {
            // ne pas laisser un APK incomplet à portée de main
            let _ = phone.shell(&["rm", "-f", &to]);
            return Err(e);
        }
        // pour qu'il apparaisse tout de suite dans le gestionnaire de fichiers
        let _ = phone.shell(&["am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", &format!("file://{to}")]);
    }
    Ok(Sent { name, parts })
}

pub fn delete(s: &Saved) -> Result<(), String> {
    std::fs::remove_dir_all(&s.dir).map_err(|e| tr!("effacement de {} impossible : {e}", "cannot delete {}: {e}", s.dir.display()))
}
