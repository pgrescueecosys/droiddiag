//! Lit des fichiers APK sur l'ordinateur : paquet, version, signature. Sans téléphone, et
//! sans rien exécuter. Un fichier abîmé ou piégé donne une erreur, jamais un plantage.
//!
//! La signature est lue, pas vérifiée : c'est Android qui la vérifie à l'installation.
use crate::lang::fr_en;
use crate::tr;
use crate::apk::Saved;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Un fichier APK : une appli entière, ou un de ses morceaux.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Apk {
    pub file: PathBuf,
    pub bytes: u64,
    pub pkg: String,
    /// Nom du morceau ; vide pour le morceau principal.
    pub split: String,
    pub code: u64,
    pub version: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    /// Processeurs pour lesquels il contient du code.
    pub abis: Vec<String>,
    /// Certificats de signature, du plus récent format au plus ancien.
    pub certs: Vec<Vec<u8>>,
}

impl Apk {
    /// Empreinte SHA-256 du certificat, comme l'affichent F-Droid ou `apksigner`.
    pub fn fingerprint(&self) -> Option<String> {
        let c = self.certs.first()?;
        Some(Sha256::digest(c).iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Même calcul que `Signature.hashCode()` d'Android, affiché par `dumpsys package`.
    pub fn android_hashes(&self) -> Vec<u32> {
        self.certs.iter().map(|c| c.iter().fold(1i32, |h, b| h.wrapping_mul(31).wrapping_add(*b as i8 as i32)) as u32).collect()
    }
}

/// Une appli prête à installer : le morceau principal, puis les autres.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub parts: Vec<Apk>,
}

impl App {
    pub fn base(&self) -> &Apk {
        &self.parts[0]
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.parts.iter().map(|p| p.file.clone()).collect()
    }

    /// Pour la déposer dans les téléchargements du téléphone avec `apk::send`.
    pub fn to_saved(&self) -> Result<Saved, String> {
        let b = self.base();
        let mut s = Saved { pkg: b.pkg.clone(), dir: b.file.parent().unwrap_or(Path::new("")).into(), files: Vec::new(), bytes: 0 };
        for p in &self.parts {
            let (h, n) = crate::apk::hash(&p.file)?;
            let name = p.file.file_name().and_then(|n| n.to_str()).ok_or(fr_en("nom de fichier illisible", "unreadable file name"))?;
            s.files.push((name.into(), h));
            s.bytes += n;
        }
        Ok(s)
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Scan {
    pub apps: Vec<App>,
    /// Fichiers écartés, et pourquoi.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Tous les APK d'un dossier et de ses sous-dossiers, ou un seul fichier. Les morceaux d'une
/// même appli, rangés dans le même dossier, sont réunis.
pub fn scan(path: &Path, on: &mut dyn FnMut(&str)) -> Result<Scan, String> {
    let mut files = Vec::new();
    if path.is_dir() {
        walk(path, 0, &mut files).map_err(|e| tr!("lecture de {} impossible : {e}", "cannot read {}: {e}", path.display()))?;
        files.sort();
    } else if path.is_file() {
        files.push(path.to_path_buf());
    } else {
        return Err(tr!("{} n'existe pas", "{} does not exist", path.display()));
    }
    let mut out = Scan::default();
    let mut groups: BTreeMap<(PathBuf, String, u64), Vec<Apk>> = BTreeMap::new();
    for (n, f) in files.iter().enumerate() {
        on(&tr!("lecture des APK : {} sur {}", "reading the APKs: {} of {}", n + 1, files.len()));
        if !ext(f, &["apk"]) {
            out.skipped.push((f.clone(), fr_en("archive de plusieurs APK : la décompresser dans un sous-dossier (c'est un ZIP), puis recommencer", "archive of several APKs: unpack it into a subfolder (it is a ZIP), then try again").into()));
            continue;
        }
        match read(f) {
            Ok(a) => groups.entry((f.parent().unwrap_or(Path::new("")).into(), a.pkg.clone(), a.code)).or_default().push(a),
            Err(e) => out.skipped.push((f.clone(), e)),
        }
    }
    let mut best: BTreeMap<String, App> = BTreeMap::new();
    for ((_, pkg, _), mut parts) in groups {
        parts.sort_by(|a, b| a.split.cmp(&b.split));
        if !parts[0].split.is_empty() {
            out.skipped.extend(parts.into_iter().map(|p| (p.file, tr!("morceau de {pkg}, sans son morceau principal", "part of {pkg}, without its main part"))));
            continue;
        }
        let mut app = App { parts: Vec::new() };
        for p in parts {
            if app.parts.last().is_some_and(|l| l.split == p.split) {
                out.skipped.push((p.file, tr!("en double avec {}", "duplicate of {}", name(&app.parts[app.parts.len() - 1].file))));
            } else {
                app.parts.push(p);
            }
        }
        // une seule version par appli : la plus récente
        let old = match best.remove(&pkg) {
            Some(b) if b.base().code >= app.base().code => (app, b),
            Some(b) => (b, app),
            None => {
                best.insert(pkg, app);
                continue;
            }
        };
        let why = tr!("{} est au moins aussi récent", "{} is at least as recent", name(&old.1.base().file));
        out.skipped.extend(old.0.parts.into_iter().map(|p| (p.file, why.clone())));
        best.insert(pkg, old.1);
    }
    out.apps = best.into_values().collect();
    Ok(out)
}

fn name(f: &Path) -> String {
    f.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn ext(f: &Path, l: &[&str]) -> bool {
    f.extension().and_then(|e| e.to_str()).is_some_and(|e| l.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() && depth < 3 {
            // un sous-dossier illisible n'empêche pas de lire le reste
            let _ = walk(&e.path(), depth + 1, out);
        } else if t.is_file() && ext(&e.path(), &["apk", "apks", "apkm", "xapk"]) {
            out.push(e.path());
        }
    }
    Ok(())
}

/// Lit un fichier APK.
pub fn read(f: &Path) -> Result<Apk, String> {
    let mut z = Zip::open(f)?;
    let bytes = z.len;
    let m = z.get("AndroidManifest.xml", 16 << 20)?.ok_or(fr_en("ce n'est pas un APK : pas de AndroidManifest.xml", "not an APK: no AndroidManifest.xml"))?;
    let mut a = manifest(&m).ok_or(fr_en("AndroidManifest.xml illisible", "unreadable AndroidManifest.xml"))?;
    if !crate::adb::valid(&a.pkg) {
        return Err(fr_en("nom de paquet absent ou incorrect", "missing or incorrect package name").into());
    }
    (a.file, a.bytes) = (f.into(), bytes);
    for (n, ..) in &z.entries {
        if let Some((abi, _)) = n.strip_prefix("lib/").and_then(|n| n.split_once('/'))
            && !a.abis.iter().any(|x| x == abi)
        {
            a.abis.push(abi.into());
        }
    }
    a.certs = certs(&mut z)?;
    if a.certs.is_empty() {
        return Err(fr_en("pas de signature : Android refusera de l'installer", "no signature: Android will refuse to install it").into());
    }
    Ok(a)
}

// ---- lecture bornée ----

fn cut(b: &[u8], at: usize, n: usize) -> Option<&[u8]> {
    b.get(at..at.checked_add(n)?)
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(cut(b, at, 2)?.try_into().ok()?) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(cut(b, at, 4)?.try_into().ok()?))
}

// ---- ZIP ----

struct Zip {
    f: std::fs::File,
    len: u64,
    /// Début du répertoire central : le bloc de signature le précède.
    dir: u64,
    /// nom, méthode, taille compressée, position de l'en-tête local
    entries: Vec<(String, usize, u64, u64)>,
}

impl Zip {
    fn open(p: &Path) -> Result<Zip, String> {
        let io = |e: std::io::Error| tr!("lecture impossible : {e}", "cannot be read: {e}");
        let mut f = std::fs::File::open(p).map_err(io)?;
        let len = f.metadata().map_err(io)?.len();
        let mut z = Zip { len, dir: 0, entries: Vec::new(), f: { f.rewind().map_err(io)?; f } };
        let bad = fr_en("fichier abîmé, ou téléchargement incomplet", "damaged file, or incomplete download");
        let n = len.min(65557);
        let tail = z.at(len - n, n).ok_or(bad)?;
        // fin du ZIP : la dernière marque dont le commentaire va bien jusqu'au bout
        let end = (0..tail.len().saturating_sub(21))
            .rev()
            .find(|&i| tail[i..].starts_with(b"PK\x05\x06") && u16_at(&tail, i + 20) == Some(tail.len() - i - 22))
            .ok_or(bad)?;
        let (size, dir) = (u32_at(&tail, end + 12).ok_or(bad)?, u32_at(&tail, end + 16).ok_or(bad)?);
        if size > 64 << 20 {
            return Err(fr_en("fichier trop gros pour un APK", "file too big for an APK").into());
        }
        z.dir = dir.into();
        let d = z.at(z.dir, size.into()).ok_or(bad)?;
        let mut i = 0;
        while cut(&d, i, 4) == Some(b"PK\x01\x02") {
            z.entries.push(entry(&d, &mut i).ok_or(bad)?);
        }
        Ok(z)
    }

    fn at(&mut self, at: u64, n: u64) -> Option<Vec<u8>> {
        if at.checked_add(n)? > self.len {
            return None;
        }
        self.f.seek(SeekFrom::Start(at)).ok()?;
        let mut v = vec![0; usize::try_from(n).ok()?];
        self.f.read_exact(&mut v).ok()?;
        Some(v)
    }

    fn get(&mut self, name: &str, max: u64) -> Result<Option<Vec<u8>>, String> {
        let Some((_, method, size, at)) = self.entries.iter().find(|e| e.0 == name).cloned() else { return Ok(None) };
        let bad = tr!("{name} illisible", "unreadable {name}");
        let h = self.at(at, 30).ok_or(&bad)?;
        let skip = 30 + u16_at(&h, 26).ok_or(&bad)? as u64 + u16_at(&h, 28).ok_or(&bad)? as u64;
        if size > max {
            return Err(bad);
        }
        let raw = self.at(at + skip, size).ok_or(&bad)?;
        // Android traite toute méthode autre que « stocké » comme du deflate
        if method == 0 {
            return Ok(Some(raw));
        }
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(raw.as_slice()).take(max).read_to_end(&mut out).map_err(|_| bad)?;
        Ok(Some(out))
    }
}

fn entry(d: &[u8], i: &mut usize) -> Option<(String, usize, u64, u64)> {
    let k = *i;
    let n = u16_at(d, k + 28)?;
    let e = (String::from_utf8_lossy(cut(d, k + 46, n)?).into_owned(), u16_at(d, k + 10)?, u32_at(d, k + 20)?.into(), u32_at(d, k + 42)?.into());
    *i = k + 46 + n + u16_at(d, k + 30)? + u16_at(d, k + 32)?;
    Some(e)
}

// ---- AndroidManifest.xml en binaire ----

fn manifest(b: &[u8]) -> Option<Apk> {
    let mut a = Apk { min_sdk: 1, ..Apk::default() };
    let (mut strings, mut ids): (Vec<String>, Vec<u32>) = (Vec::new(), Vec::new());
    let (mut code, mut major, mut found) = (0u32, 0u32, false);
    let mut i = u16_at(b, 2)?;
    while let (Some(kind), Some(head), Some(size)) = (u16_at(b, i), u16_at(b, i + 2), u32_at(b, i + 4)) {
        let size = size as usize;
        if size < 8 {
            return None;
        }
        // dernier bloc annoncé trop long : on lit ce qu'il y a
        let c = &b[i..b.len().min(i.checked_add(size)?)];
        match kind {
            1 if strings.is_empty() => strings = pool(c)?,
            0x180 => ids = (head..c.len()).step_by(4).filter_map(|k| u32_at(c, k)).collect(),
            0x102 => {
                let word = |k: u32| strings.get(k as usize).map(String::as_str);
                let tag = word(u32_at(c, head + 4)?).unwrap_or_default();
                let (first, step, n) = (head + u16_at(c, head + 8)?, u16_at(c, head + 10)?, u16_at(c, head + 12)?);
                for k in 0..n {
                    let o = first + k * step;
                    let key = u32_at(c, o + 4)?;
                    let id = ids.get(key as usize).copied().unwrap_or(0);
                    let (vt, v) = (*c.get(o + 15)?, u32_at(c, o + 16)?);
                    let text = || word(if vt == 3 { v } else { u32_at(c, o + 8).unwrap_or(u32::MAX) }).unwrap_or_default().to_string();
                    // un entier, parfois écrit en texte
                    let num = || if vt >= 0x10 { v } else { text().parse().unwrap_or(0) };
                    match (tag, id, word(key).unwrap_or_default()) {
                        ("manifest", 0x0101_021b, _) => code = num(),
                        ("manifest", 0x0101_0576, _) => major = num(),
                        ("manifest", 0x0101_021c, _) => a.version = if vt >= 0x10 { v.to_string() } else { text() },
                        ("manifest", 0, "package") => a.pkg = text(),
                        ("manifest", 0, "split") => a.split = text(),
                        ("uses-sdk", 0x0101_020c, _) => a.min_sdk = num(),
                        ("uses-sdk", 0x0101_0270, _) => a.target_sdk = num(),
                        _ => {}
                    }
                }
                found |= tag == "manifest";
            }
            _ => {}
        }
        i += size;
    }
    a.code = (u64::from(major) << 32) | u64::from(code);
    a.target_sdk = a.target_sdk.max(a.min_sdk);
    a.version = a.version.chars().filter(|c| !c.is_control()).take(60).collect();
    found.then_some(a)
}

/// Table des textes, en UTF-8 ou en UTF-16.
fn pool(c: &[u8]) -> Option<Vec<String>> {
    let (head, n) = (u16_at(c, 2)?, u32_at(c, 8)? as usize);
    let (utf8, start) = (u32_at(c, 16)? & 0x100 != 0, u32_at(c, 20)? as usize);
    if n > c.len() / 4 {
        return None;
    }
    let one = |k: usize| -> Option<String> {
        let mut o = start.checked_add(u32_at(c, head + k * 4)? as usize)?;
        if utf8 {
            // deux longueurs : en caractères, puis en octets
            let mut len = 0;
            for _ in 0..2 {
                len = *c.get(o)? as usize;
                o += 1;
                if len & 0x80 != 0 {
                    len = (len & 0x7f) << 8 | *c.get(o)? as usize;
                    o += 1;
                }
            }
            return Some(String::from_utf8_lossy(cut(c, o, len)?).into_owned());
        }
        let mut len = u16_at(c, o)?;
        o += 2;
        if len & 0x8000 != 0 {
            len = (len & 0x7fff) << 16 | u16_at(c, o)?;
            o += 2;
        }
        let w: Vec<u16> = cut(c, o, len.checked_mul(2)?)?.chunks(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        Some(String::from_utf16_lossy(&w))
    };
    Some((0..n).map(|k| one(k).unwrap_or_default()).collect())
}

// ---- signatures ----

/// Premier certificat de chaque signataire : formats v3, v3.1, v2, puis v1.
fn certs(z: &mut Zip) -> Result<Vec<Vec<u8>>, String> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    let mut add = |c: Vec<u8>| {
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    };
    if let Some(b) = block(z) {
        for id in [0xf053_68c0u32, 0x1b93_ad61, 0x7109_871a] {
            for (_, v) in b.iter().filter(|(k, _)| *k == id) {
                signers(v).unwrap_or_default().into_iter().for_each(&mut add);
            }
        }
    }
    let v1 = |n: &str| {
        let u = n.to_ascii_uppercase();
        u.starts_with("META-INF/") && u.matches('/').count() == 1 && [".RSA", ".DSA", ".EC"].iter().any(|e| u.ends_with(e))
    };
    let names: Vec<String> = z.entries.iter().map(|e| e.0.clone()).filter(|n| v1(n)).collect();
    for n in names {
        if let Some(d) = z.get(&n, 4 << 20)?
            && let Some(c) = pkcs7(&d)
        {
            add(c.to_vec());
        }
    }
    Ok(out)
}

/// Bloc de signature, juste avant le répertoire central : paires (numéro, contenu).
fn block(z: &mut Zip) -> Option<Vec<(u32, Vec<u8>)>> {
    let foot = z.at(z.dir.checked_sub(24)?, 24)?;
    if &foot[8..] != b"APK Sig Block 42" {
        return None;
    }
    let size = u64::from_le_bytes(foot[..8].try_into().ok()?);
    if !(24..=64 << 20).contains(&size) {
        return None;
    }
    let b = z.at(z.dir.checked_sub(size)?, size - 24)?;
    let (mut i, mut out) = (0, Vec::new());
    while let Some(l) = cut(&b, i, 8) {
        let l = usize::try_from(u64::from_le_bytes(l.try_into().ok()?)).ok()?;
        let p = cut(&b, i + 8, l)?;
        out.push((u32_at(p, 0)?, p[4..].to_vec()));
        i += 8 + l;
    }
    Some(out)
}

/// Un champ précédé de sa longueur ; rend le champ et ce qui le suit.
fn field(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = u32_at(b, 0)? as usize;
    Some((cut(b, 4, n)?, &b[4 + n..]))
}

fn signers(b: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (mut l, _) = field(b)?;
    let mut out = Vec::new();
    while !l.is_empty() {
        let (signer, next) = field(l)?;
        let (data, _) = field(signer)?;
        let (_digests, rest) = field(data)?;
        let (list, _) = field(rest)?;
        if let Some((c, _)) = field(list) {
            out.push(c.to_vec());
        }
        l = next;
    }
    Some(out)
}

/// Un élément DER : (étiquette, contenu, élément entier, suite).
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8], &[u8])> {
    let (tag, l) = (*b.first()?, *b.get(1)? as usize);
    let (n, at) = if l < 0x80 {
        (l, 2)
    } else {
        let k = l & 0x7f;
        if k == 0 || k > 4 {
            return None;
        }
        (cut(b, 2, k)?.iter().fold(0usize, |n, x| n << 8 | *x as usize), 2 + k)
    };
    let c = cut(b, at, n)?;
    Some((tag, c, &b[..at + n], &b[at + n..]))
}

/// Certificat du signataire dans une signature v1 : celui dont le numéro de série est cité
/// par le signataire, sinon le premier.
fn pkcs7(b: &[u8]) -> Option<&[u8]> {
    let (_, info, ..) = der(b)?;
    let (_, _, _, rest) = der(info)?;
    let (_, wrap, ..) = der(rest)?;
    let (_, mut data, ..) = der(wrap)?;
    let (mut all, mut wanted) = (Vec::new(), None);
    while let Some((tag, c, _, next)) = der(data) {
        if tag == 0xa0 {
            let mut l = c;
            while let Some((_, _, whole, n)) = der(l) {
                all.push(whole);
                l = n;
            }
        } else if tag == 0x31 && !all.is_empty() {
            // SignerInfo { version, { émetteur, numéro } … }
            wanted = der(c).and_then(|(_, s, ..)| der(der(s)?.3)).and_then(|(_, id, ..)| der(der(id)?.3)).map(|x| x.2);
        }
        data = next;
    }
    let serial = |c: &[u8]| -> Option<Vec<u8>> {
        let (_, tbs, ..) = der(der(c)?.1)?;
        let first = der(tbs)?;
        Some(if first.0 == 0xa0 { der(first.3)?.2 } else { first.2 }.to_vec())
    };
    all.iter().find(|c| serial(c).as_deref() == wanted).or(all.first()).copied()
}
