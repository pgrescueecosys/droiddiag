//! Un dossier par téléphone : choix, rapports, relevés et journaux.
//! Rien n'est jamais écrasé, sauf le fichier de choix.
use crate::tr;
use crate::rules::Choices;
use crate::snapshot::{Snapshot, clean, decode};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub struct Store {
    pub base: PathBuf,
}

impl Store {
    /// Dossier demandé, sinon celui de `locate`.
    pub fn new(chosen: Option<PathBuf>) -> Store {
        let var = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let config = if cfg!(windows) { var("APPDATA") } else { var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config"))) };
        let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        Store { base: chosen.unwrap_or_else(|| locate(exe.as_deref(), config.as_deref(), home.as_deref())) }
    }

    /// Dossiers des téléphones qui ont des journaux, des états ou des copies d'APK.
    pub fn folders(&self) -> Vec<Folder> {
        let dirs = std::fs::read_dir(&self.base).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
        let mut l: Vec<Folder> = dirs.map(|dir| Folder { dir, shared: PathBuf::new() }).filter(|f| !f.old_logs(true).is_empty() || !crate::apk::saved(f).is_empty()).collect();
        l.sort_by(|a, b| a.dir.cmp(&b.dir));
        l
    }

    /// Part de la hauteur donnée aux actions dans la fenêtre.
    pub fn split(&self) -> f32 {
        self.setting("actions").and_then(|v| v.parse::<f32>().ok()).filter(|v| (0.2..=0.85).contains(v)).unwrap_or(0.55)
    }

    pub fn save_split(&self, v: f32) -> Result<(), String> {
        self.save_setting("actions", &format!("{v:.3}"))
    }

    /// Réglage de la fenêtre : une ligne « nom=valeur ».
    pub fn setting(&self, name: &str) -> Option<String> {
        let t = std::fs::read_to_string(self.base.join("reglages.conf")).ok()?;
        t.lines().find_map(|l| Some(l.split_once('=').filter(|(n, _)| n.trim() == name)?.1.trim().to_string()))
    }

    /// Change un réglage sans toucher aux autres.
    pub fn save_setting(&self, name: &str, value: &str) -> Result<(), String> {
        let f = self.base.join("reglages.conf");
        let old = std::fs::read_to_string(&f).unwrap_or_default();
        let mut t: String = old.lines().filter(|l| l.split_once('=').is_some_and(|(n, _)| n.trim() != name)).map(|l| format!("{l}\n")).collect();
        t += &format!("{name}={value}\n");
        std::fs::create_dir_all(&self.base).and_then(|_| std::fs::write(&f, t)).map_err(|e| fail(&f, e))
    }

    /// Deux téléphones du même modèle ont chacun leur dossier.
    pub fn phone(&self, snap: &Snapshot, serial: &str) -> Folder {
        let id = clean(serial);
        let end = &id[id.len().saturating_sub(4)..];
        let name = if end.is_empty() { snap.device() } else { format!("{}-{end}", snap.device()) };
        Folder { dir: self.base.join(name), shared: self.base.join(format!("choix-{}.txt", snap.device())) }
    }
}

/// À côté du programme (portable), sinon le dossier de config
/// du système (installé). Les emplacements de la version 0.4 sont encore reconnus.
pub fn locate(exe: Option<&Path>, config: Option<&Path>, home: Option<&Path>) -> PathBuf {
    if let Some(d) = exe {
        let old = d.join("droiddiag-data");
        if old.is_dir() {
            return old;
        }
        // en root, /usr/bin est inscriptible aussi : un dossier système n'est jamais portable
        if !system_dir(d) && writable(d) {
            return d.into();
        }
    }
    let conf = config.map(|c| c.join("droiddiag"));
    let old = home.map(|h| h.join("droiddiag")).filter(|d| d.is_dir());
    match (conf, old) {
        (Some(c), Some(o)) if !c.is_dir() => o,
        (Some(c), _) => c,
        (None, o) => o.unwrap_or_else(|| "droiddiag".into()),
    }
}

fn system_dir(d: &Path) -> bool {
    let windows = ["ProgramFiles", "ProgramFiles(x86)", "SystemRoot"].into_iter().filter_map(std::env::var_os).map(PathBuf::from);
    ["/usr", "/bin", "/sbin", "/opt", "/snap"].into_iter().map(PathBuf::from).chain(windows).any(|s| d.starts_with(s))
}

fn writable(d: &Path) -> bool {
    let probe = d.join(format!(".droiddiag-{}", std::process::id()));
    let ok = OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    if ok {
        let _ = std::fs::remove_file(&probe);
    }
    ok
}

#[derive(Debug, Clone)]
pub struct Folder {
    pub dir: PathBuf,
    /// Choix valables pour tout un modèle, posés à côté des dossiers.
    shared: PathBuf,
}

impl Folder {
    pub fn choices(&self) -> Result<Choices, String> {
        for f in [self.dir.join("choix.txt"), self.shared.clone()] {
            if f.is_file() {
                return Choices::parse(&read(&f)?).map_err(|e| tr!("{} : {e}", "{}: {e}", f.display()));
            }
        }
        Ok(Choices::default())
    }

    pub fn save_choices(&self, c: &Choices) -> Result<(), String> {
        self.make()?;
        // écrit à côté puis renommé : une coupure ne laisse pas un fichier à moitié écrit
        let (f, tmp) = (self.dir.join("choix.txt"), self.dir.join("choix.tmp"));
        std::fs::write(&tmp, c.to_text()).and_then(|_| std::fs::rename(&tmp, &f)).map_err(|e| fail(&f, e))
    }

    fn make(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| fail(&self.dir, e))
    }

    /// `rapport-001.txt`, puis 002… : la suite du plus grand numéro présent.
    pub fn save_report(&self, text: &str) -> Result<PathBuf, String> {
        self.make()?;
        let last = self.files("rapport-").iter().filter_map(|n| n.parse::<u32>().ok()).max().unwrap_or(0);
        for n in last + 1.. {
            match write_new(&self.dir.join(format!("rapport-{n:03}.txt")), text) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(fail(&self.dir, e)),
                Ok(p) => return Ok(p),
            }
        }
        unreachable!()
    }

    pub fn save_snapshot(&self, when: &str, s: &Snapshot) -> Result<PathBuf, String> {
        self.make()?;
        let f = self.dir.join(format!("etat-{when}.txt"));
        write_new(&f, &s.to_text()).map_err(|e| fail(&f, e))
    }

    pub fn new_journal(&self, when: &str) -> Result<(PathBuf, std::fs::File), String> {
        self.make()?;
        let f = self.dir.join(format!("journal-{when}.txt"));
        let h = OpenOptions::new().write(true).create_new(true).open(&f).map_err(|e| fail(&f, e))?;
        Ok((f, h))
    }

    /// Journaux, du plus récent au plus ancien.
    pub fn journals(&self) -> Vec<PathBuf> {
        let mut l = self.files("journal-");
        l.sort();
        l.iter().rev().map(|n| self.dir.join(format!("journal-{n}.txt"))).collect()
    }

    /// Ce téléphone interdit de désactiver les applis du système : appris d'un journal, ou
    /// retenu lors d'une purge.
    pub fn locked(&self) -> bool {
        self.memo("verrouille") || self.journals().iter().any(|j| read(j).is_ok_and(|t| t.contains(crate::action::LOCKED)))
    }

    /// Une opération a déjà eu lieu sur ce téléphone.
    pub fn used(&self) -> bool {
        self.memo("deja-utilise") || !self.journals().is_empty()
    }

    fn memo(&self, word: &str) -> bool {
        std::fs::read_to_string(self.dir.join("memo.txt")).is_ok_and(|t| t.lines().any(|l| l.trim() == word))
    }

    /// Journaux et états à purger. Sans `all`, garde ceux qui servent encore à revenir en arrière.
    pub fn old_logs(&self, all: bool) -> Vec<PathBuf> {
        let mut js = self.journals();
        js.reverse();
        let texts: Vec<(PathBuf, String)> = js.into_iter().map(|j| { let t = read(&j).unwrap_or_default(); (j, t) }).collect();
        // applis encore enlevées une fois tous les journaux rejoués dans l'ordre
        let mut off = std::collections::BTreeSet::new();
        // applis installées par l'outil et pas retirées depuis
        let mut new = std::collections::BTreeSet::new();
        for (_, t) in &texts {
            new.extend(crate::action::installs(t));
            for p in t.lines().filter_map(|l| l.strip_prefix("ok uninstall ")) {
                new.remove(p.trim());
            }
            off.extend(crate::action::parse_journal(t).map(|x| x.1).unwrap_or_default());
            for p in t.lines().filter_map(|l| l.strip_prefix("ok restore ")) {
                off.remove(p.trim());
            }
        }
        let useful = |t: &str| crate::action::installs(t).iter().any(|p| new.contains(p)) || crate::action::parse_journal(t).is_ok_and(|(_, l)| l.iter().any(|p| off.contains(p)));
        let kept: Vec<String> = texts.iter().filter(|(_, t)| !all && useful(t)).filter_map(|(j, _)| stamp(j)).collect();
        ["journal-", "etat-"]
            .into_iter()
            .flat_map(|s| self.files(s).into_iter().map(move |n| (s, n)))
            .filter(|(_, n)| !kept.contains(n))
            .map(|(s, n)| self.dir.join(format!("{s}{n}.txt")))
            .collect()
    }

    /// Efface ces fichiers, après avoir retenu ce que les journaux ont appris.
    pub fn purge(&self, all: bool) -> Result<usize, String> {
        let l = self.old_logs(all);
        if l.is_empty() {
            return Ok(0);
        }
        let mut m = String::new();
        if self.used() {
            m += "deja-utilise\n";
        }
        if self.locked() {
            m += "verrouille\n";
        }
        let memo = self.dir.join("memo.txt");
        std::fs::write(&memo, m).map_err(|e| fail(&memo, e))?;
        for f in &l {
            std::fs::remove_file(f).map_err(|e| tr!("effacement de {} impossible : {e}", "cannot delete {}: {e}", f.display()))?;
        }
        Ok(l.len())
    }

    fn files(&self, start: &str) -> Vec<String> {
        let part = |n: &str| Some(n.strip_prefix(start)?.strip_suffix(".txt")?.to_string());
        std::fs::read_dir(&self.dir).into_iter().flatten().flatten().filter_map(|e| part(e.file_name().to_str()?)).collect()
    }
}

fn stamp(journal: &Path) -> Option<String> {
    Some(journal.file_name()?.to_str()?.strip_prefix("journal-")?.strip_suffix(".txt")?.into())
}

/// Lit un fichier texte, quel que soit l'encodage que Windows lui a donné.
pub fn read(f: &Path) -> Result<String, String> {
    decode(&std::fs::read(f).map_err(|e| tr!("lecture de {} impossible : {e}", "cannot read {}: {e}", f.display()))?)
}

/// Écrit un fichier qui n'existe pas encore.
pub fn write_new(f: &Path, text: &str) -> std::io::Result<PathBuf> {
    // Sous Windows, BOM et CRLF : le Bloc-notes et PowerShell affichent alors bien les accents.
    let text = if cfg!(windows) { format!("\u{feff}{}", text.replace('\n', "\r\n")) } else { text.to_string() };
    let mut h = OpenOptions::new().write(true).create_new(true).open(f)?;
    h.write_all(text.as_bytes())?;
    h.sync_all()?;
    Ok(f.into())
}

fn fail(f: &Path, e: std::io::Error) -> String {
    tr!("écriture de {} impossible : {e}", "cannot write {}: {e}", f.display())
}
