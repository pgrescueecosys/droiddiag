//! Liste UAD-NG : celle du programme, ou une plus récente téléchargée à la demande.
use crate::lang::{english, fr_en};
use crate::tr;
use crate::rules::{Rules, Verdict};
use std::path::Path;
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig};

pub const URL: &str =
    "https://raw.githubusercontent.com/Universal-Debloater-Alliance/universal-android-debloater-next-generation/main/resources/assets/uad_lists.json";

/// Date (AAAAMMJJ) de la liste intégrée : à changer avec `data/uad_lists.json`.
pub const BUILTIN: &str = "20261225";

/// La liste la plus récente : intégrée, ou téléchargée dans `dir`. Une liste enregistrée
/// illisible est ignorée, et signalée.
pub fn load(dir: &Path) -> (Rules, Option<String>) {
    let date = |n: &str| n.strip_prefix("uad-")?.strip_suffix(".json").filter(|d| is_date(d)).map(String::from);
    let mut l: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| date(e.file_name().to_str()?)).collect();
    l.sort();
    let Some(d) = l.pop().filter(|d| d.as_str() >= BUILTIN) else { return (Rules::builtin(), None) };
    let f = dir.join(format!("uad-{d}.json"));
    match std::fs::read_to_string(&f).map_err(|e| e.to_string()).and_then(|t| check(&t, &d)) {
        Ok(r) => (r, None),
        Err(e) => (Rules::builtin(), Some(tr!("{} ignorée, liste intégrée utilisée : {e}", "{} ignored, built-in list used: {e}", f.display()))),
    }
}

/// Télécharge, vérifie, enregistre. En cas d'échec, rien ne change.
pub fn update(url: &str, dir: &Path) -> Result<Rules, String> {
    let (text, date) = download(url)?;
    let rules = check(&text, &date)?;
    let f = dir.join(format!("uad-{date}.json"));
    let tmp = dir.join("uad.tmp");
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&tmp, &text))
        .and_then(|_| std::fs::rename(&tmp, &f))
        .map_err(|e| tr!("écriture de {} impossible : {e}", "cannot write {}: {e}", f.display()))?;
    Ok(rules)
}

fn download(url: &str) -> Result<(String, String), String> {
    // certificats du système : un antivirus ou un proxy d'entreprise peut en ajouter
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).tls_config(tls).build().into();
    let hint = fr_en("Vérifier la connexion, et la date de l'ordinateur : fausse, elle bloque les sites sécurisés.", "Check the connection, and the computer's date: when it is wrong, secure sites are blocked.");
    let mut r = agent.get(url).call().map_err(|e| tr!("téléchargement impossible ({e}). {hint}", "download failed ({e}). {hint}"))?;
    // date du serveur : l'horloge d'une clé de dépannage peut être fausse
    let date = r.headers().get("date").and_then(|d| http_date(d.to_str().ok()?)).ok_or(fr_en("réponse sans date : liste non utilisée", "answer without a date: list not used"))?;
    let text = r.body_mut().with_config().limit(30_000_000).read_to_string().map_err(|e| tr!("téléchargement interrompu ({e})", "download interrupted ({e})"))?;
    Ok((text, date))
}

/// Refuse une liste tronquée ou dénaturée : elle ferait perdre des protections.
fn check(text: &str, date: &str) -> Result<Rules, String> {
    let r = Rules::with_list(text, date)?;
    let base = Rules::builtin();
    if r.len() * 10 < base.len() * 8 {
        return Err(tr!("liste incomplète : {} paquets au lieu d'environ {}", "incomplete list: {} packages instead of about {}", r.len(), base.len()));
    }
    let danger = |r: &Rules| r.count_removal("Unsafe");
    if danger(&r) * 10 < danger(&base) * 7 {
        return Err(fr_en("liste douteuse : trop peu de paquets classés dangereux", "doubtful list: too few packages rated unsafe").into());
    }
    Ok(r)
}

/// Paquets, parmi ceux donnés, dont l'avis change entre deux listes.
pub fn changes<'a>(old: &Rules, new: &Rules, pkgs: impl Iterator<Item = &'a str>) -> Vec<(&'a str, Verdict, Verdict)> {
    pkgs.map(|p| (p, old.advice(p).verdict, new.advice(p).verdict)).filter(|(_, a, b)| a != b).collect()
}

/// « Fri, 25 Dec 2026 15:55:00 GMT » → « 20261225 ».
fn http_date(s: &str) -> Option<String> {
    let w: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|m| Some(m) == w.get(2))? + 1;
    let d = format!("{:0>4}{m:02}{:0>2}", w.get(3)?, w.get(1)?);
    is_date(&d).then_some(d)
}

fn is_date(d: &str) -> bool {
    d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit())
}

/// « 20261225 » → « 25/12/2026 », ou « 2026-12-25 » en anglais.
pub fn show_date(d: &str) -> String {
    if is_date(d) && english() { format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]) } else if is_date(d) { format!("{}/{}/{}", &d[6..], &d[4..6], &d[..4]) } else { d.into() }
}
