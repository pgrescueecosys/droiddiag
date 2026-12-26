//! Lignes du rapport : chaque appli du téléphone, son état, son groupe.
use crate::lang::fr_en;
use crate::tr;
use crate::action::Kind;
use crate::apk;
use crate::store::Folder;
use crate::rules::{Advice, Choices, Rules, Verdict};
use crate::snapshot::Snapshot;
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Active,
    Disabled,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    First,
    Second,
    Choice,
    Off,
    Kept,
    Protected,
    Manual,
    Uad,
    Leave,
    System,
    Never,
    User,
}

pub const GROUPS: [Group; 12] = [
    Group::First,
    Group::Second,
    Group::Choice,
    Group::Off,
    Group::Kept,
    Group::Protected,
    Group::Manual,
    Group::Uad,
    Group::Leave,
    Group::System,
    Group::Never,
    Group::User,
];

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::First => fr_en("Premier lot", "First batch"),
            Group::Second => fr_en("Deuxième lot", "Second batch"),
            Group::Choice => fr_en("À toi de voir", "Up to you"),
            Group::Off => fr_en("Désactivées ou retirées", "Disabled or removed"),
            Group::Kept => fr_en("Gardées par toi", "Kept by you"),
            Group::Protected => fr_en("À protéger", "To protect"),
            Group::Manual => fr_en("Installées à la main", "Installed by hand"),
            Group::Uad => fr_en("Retirables, non vérifiées", "Removable, not reviewed"),
            Group::Leave => fr_en("Peu d'intérêt", "Little to gain"),
            Group::System => fr_en("Utiles au système", "Useful to the system"),
            Group::Never => fr_en("Dangereuses", "Dangerous"),
            Group::User => fr_en("Autres applis installées", "Other installed apps"),
        }
    }

    pub fn legend(self) -> &'static str {
        match self {
            Group::First => fr_en("publicité, pistage et applis d'opérateurs : à traiter en premier", "ads, tracking and carrier apps: handle these first"),
            Group::Second => fr_en("après un redémarrage et quelques jours sans souci", "after a reboot and a few trouble-free days"),
            Group::Choice => fr_en("retirables, mais tu t'en sers peut-être", "removable, but you may be using them"),
            Group::Off => fr_en("par toi, un autre outil ou le fabricant", "by you, another tool or the manufacturer"),
            Group::Kept => fr_en("d'après tes choix : jamais dans un lot", "from your choices: never in a batch"),
            Group::Protected => fr_en("doivent continuer à marcher : à tester après chaque lot", "must keep working: test them after each batch"),
            Group::Manual => fr_en("hors magasin : ce n'est pas un défaut, mais leurs mises à jour sont à suivre", "from outside a store: not a fault, but you have to follow their updates yourself"),
            Group::Uad => fr_en("conseillées par UAD-NG, sans avis en français : une par une, après lecture", "recommended by UAD-NG, not reviewed by droiddiag: one at a time, after reading"),
            Group::Leave => fr_en("gain faible ou effet mal connu : à toi de décider", "small gain or poorly known effect: your decision"),
            Group::System => fr_en("une fonction peut disparaître : avertissement avant d'agir", "a feature may disappear: you are warned before anything happens"),
            Group::Never => fr_en("le téléphone peut ne plus démarrer : à déverrouiller une par une", "the phone may no longer start: unlock them one at a time"),
            Group::User => fr_en("désactivables, ou retirables avec copie de leur APK", "can be disabled, or removed with a copy of their APK"),
        }
    }
}

/// Ce que l'on montre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// Ce qui appelle une décision, et ce qui a déjà été fait.
    #[default]
    Normal,
    /// Seulement ce qui est proposé.
    Proposed,
    All,
}

impl View {
    pub fn shows(self, g: Group) -> bool {
        match self {
            View::All => true,
            View::Proposed => matches!(g, Group::First | Group::Second),
            View::Normal => !matches!(g, Group::Uad | Group::Leave | Group::System | Group::Never | Group::User),
        }
    }
}

/// Avertissement avant d'enlever une appli. Aucun n'est un refus définitif.
#[derive(Debug, Clone, PartialEq)]
pub enum Risk {
    None,
    /// Peu d'intérêt, ou effet mal connu.
    Note(String),
    /// Une fonction peut être perdue.
    Warn(String),
    /// Le téléphone peut ne plus démarrer : une seule à la fois, et confirmée par son nom.
    Danger(String),
}

impl Risk {
    pub fn text(&self) -> &str {
        match self {
            Risk::None => "",
            Risk::Note(t) | Risk::Warn(t) | Risk::Danger(t) => t,
        }
    }

    pub fn danger(&self) -> bool {
        matches!(self, Risk::Danger(_))
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub pkg: String,
    pub state: State,
    pub system: bool,
    pub installer: Option<String>,
    /// Rôles tenus en ce moment (clavier, écran d'accueil…).
    pub roles: Vec<String>,
    pub kept: bool,
    pub advice: Advice,
    pub group: Group,
    /// Une copie de son APK est sur l'ordinateur.
    pub saved: bool,
}

/// Rôle en clair. Les relevés gardent le nom français, dans les deux langues.
pub fn role(r: &str) -> &str {
    match r {
        "écran d'accueil" => fr_en("écran d'accueil", "home screen"),
        "clavier" => fr_en("clavier", "keyboard"),
        "téléphone" => fr_en("téléphone", "phone"),
        "accessibilité" => fr_en("accessibilité", "accessibility"),
        "lecture des notifications" => fr_en("lecture des notifications", "notification access"),
        r => r,
    }
}

impl Item {
    pub fn roles_text(&self) -> String {
        self.roles.iter().map(|r| role(r)).collect::<Vec<_>>().join(", ")
    }

    fn removable(&self) -> bool {
        self.roles.is_empty() && matches!(self.advice.verdict, Verdict::First | Verdict::Second | Verdict::Choice | Verdict::Uad)
    }

    /// Seul un fait empêche d'agir. Pour le reste, l'outil prévient (`risk`) et
    /// l'utilisateur décide.
    pub fn can_disable(&self) -> Result<(), String> {
        if self.state == State::Active { Ok(()) } else { Err(fr_en("déjà désactivée ou retirée", "already disabled or removed").into()) }
    }

    /// Une appli du système revient sans son APK ; pour une appli ordinaire, l'APK est copié avant.
    pub fn can_uninstall(&self) -> Result<(), String> {
        if self.state == State::Removed { Err(fr_en("déjà retirée", "already removed").into()) } else { Ok(()) }
    }

    pub fn can_restore(&self) -> Result<(), String> {
        if self.state == State::Active { Err(fr_en("déjà en service", "already in use").into()) } else { Ok(()) }
    }

    /// Ce qu'il faut savoir avant d'enlever cette appli.
    pub fn risk(&self) -> Risk {
        let vital = |r: &String| matches!(r.as_str(), "écran d'accueil" | "clavier");
        if self.roles.iter().any(vital) {
            return Risk::Danger(tr!("En service : {}. Sans remplaçante, le téléphone peut devenir inutilisable.", "In use: {}. Without a replacement, the phone may become unusable.", self.roles_text()));
        }
        match self.advice.verdict {
            Verdict::Never => Risk::Danger(self.advice.why.clone()),
            _ if !self.roles.is_empty() => Risk::Warn(tr!("En service : {}. Prévoir une remplaçante.", "In use: {}. Have a replacement ready.", self.roles_text())),
            Verdict::Protected => Risk::Warn(tr!("{} Elle ne marchera plus.", "{} It will stop working.", self.advice.why)),
            Verdict::System if self.system => Risk::Warn(fr_en("Utile au système d'après UAD-NG : une fonction peut disparaître.", "Useful to the system according to UAD-NG: a feature may disappear.").into()),
            Verdict::Unknown if self.system => Risk::Warn(fr_en("Appli du système inconnue d'UAD-NG : effet non prévisible.", "System app unknown to UAD-NG: effect cannot be predicted.").into()),
            Verdict::Leave => Risk::Note(self.advice.why.clone()),
            _ => Risk::None,
        }
    }

    /// Désactivée d'origine par le système, sans doute pour une bonne raison.
    pub fn restore_note(&self) -> Option<&'static str> {
        let odd = matches!(self.advice.verdict, Verdict::Never | Verdict::System | Verdict::Unknown);
        (self.state == State::Disabled && odd).then_some(fr_en("Sans doute désactivée d'origine par le système.", "Probably disabled by the system from the start."))
    }

    pub fn origin(&self) -> String {
        match self.installer.as_deref() {
            _ if self.system => fr_en("livrée avec le téléphone", "shipped with the phone").into(),
            None => fr_en("inconnue", "unknown").into(),
            Some("com.android.vending") => "Play Store".into(),
            Some("com.xiaomi.mipicks" | "com.xiaomi.discover") => fr_en("magasin Xiaomi", "Xiaomi store").into(),
            Some("org.fdroid.fdroid") => "F-Droid".into(),
            Some("android") => fr_en("installée par le système", "installed by the system").into(),
            Some(o) if by_hand(o) => fr_en("à la main", "by hand").into(),
            Some(o) => o.into(),
        }
    }

    pub fn state_text(&self) -> &'static str {
        match self.state {
            State::Active => fr_en("en service", "in use"),
            State::Disabled => fr_en("désactivée", "disabled"),
            State::Removed if self.system => fr_en("retirée, peut être remise", "removed, can be restored"),
            State::Removed => fr_en("retirée, peut être remise depuis la copie de son APK", "removed, can be restored from the copy of its APK"),
        }
    }
}

/// Paquets qui servent à poser un APK à la main.
fn by_hand(installer: &str) -> bool {
    installer.ends_with(".packageinstaller") || matches!(installer, "com.google.android.apps.nbu.files" | "com.android.shell")
}

pub struct Report {
    pub snap: Snapshot,
    pub items: Vec<Item>,
    pub list_len: usize,
    pub list_date: String,
    /// Ce téléphone a déjà refusé de désactiver des applis du système : les retirer.
    pub locked: bool,
}

pub fn analyse(snap: Snapshot, rules: &Rules, choices: &Choices) -> Report {
    let mut items = Vec::new();
    let mut names: Vec<&String> = snap.system.iter().chain(snap.user.keys()).chain(&snap.removed).chain(&snap.disabled).collect();
    names.sort();
    names.dedup();
    for p in names {
        let user = snap.user.get(p);
        let state = if snap.disabled.contains(p) {
            State::Disabled
        } else if snap.installed(p) {
            State::Active
        } else {
            State::Removed
        };
        let mut i = Item {
            pkg: p.clone(),
            state,
            system: user.is_none(),
            installer: user.cloned().flatten(),
            roles: snap.roles.iter().filter(|(_, x)| x == p).map(|(r, _)| r.clone()).collect(),
            kept: choices.keeps(p),
            advice: rules.advice(p),
            group: Group::User,
            saved: false,
        };
        i.roles.dedup();
        i.group = group(&i);
        // garder n'a de sens que pour ce que l'on pourrait retirer
        i.kept &= i.removable();
        items.push(i);
    }
    Report { snap, items, list_len: rules.len(), list_date: rules.date.clone(), locked: false }
}

fn group(i: &Item) -> Group {
    if i.state != State::Active {
        return Group::Off;
    }
    let g = match i.advice.verdict {
        Verdict::First => Group::First,
        Verdict::Second => Group::Second,
        Verdict::Choice => Group::Choice,
        Verdict::Protected => Group::Protected,
        Verdict::Never => Group::Never,
        _ if !i.system && i.installer.as_deref().is_some_and(by_hand) => Group::Manual,
        _ if !i.system => Group::User,
        Verdict::Uad => Group::Uad,
        Verdict::Leave => Group::Leave,
        Verdict::System | Verdict::Unknown => Group::System,
    };
    let open = matches!(g, Group::First | Group::Second | Group::Choice | Group::Uad);
    if open && !i.roles.is_empty() {
        Group::Protected
    } else if open && i.kept {
        Group::Kept
    } else {
        g
    }
}

impl Report {
    /// Ajoute ce que le dossier de ce téléphone sait : refus déjà vus, copies d'APK.
    pub fn with_folder(mut self, folder: &Folder, rules: &Rules) -> Report {
        self.locked = folder.locked();
        for s in apk::saved(folder) {
            if let Ok(n) = self.items.binary_search_by(|i| i.pkg.cmp(&s.pkg)) {
                self.items[n].saved = true;
                continue;
            }
            // retirée : le téléphone ne la cite plus, seule la copie la rappelle
            let n = self.items.partition_point(|i| i.pkg < s.pkg);
            let advice = rules.advice(&s.pkg);
            let (roles, installer) = (Vec::new(), None);
            self.items.insert(n, Item { pkg: s.pkg, state: State::Removed, system: false, installer, roles, kept: false, advice, group: Group::Off, saved: true });
        }
        self
    }

    /// Façon d'enlever une appli qui a des chances de marcher sur ce téléphone.
    pub fn best(&self, i: &Item) -> Kind {
        if self.locked && i.system { Kind::Uninstall } else { Kind::Disable }
    }

    pub fn get(&self, pkg: &str) -> Option<&Item> {
        self.items.binary_search_by(|i| i.pkg.as_str().cmp(pkg)).ok().map(|n| &self.items[n])
    }

    pub fn count(&self, g: Group) -> usize {
        self.items.iter().filter(|i| i.group == g).count()
    }

    pub fn lock_text(&self) -> &'static str {
        match self.snap.prop("ro.boot.flash.locked") {
            "1" => fr_en("verrouillé", "locked"),
            "0" => fr_en("déverrouillé", "unlocked"),
            _ => fr_en("inconnu", "unknown"),
        }
    }

    pub fn to_text(&self, view: View) -> String {
        let s = &self.snap;
        let mut o = String::new();
        let _ = writeln!(o, "droiddiag {}\n", crate::VERSION);
        let _ = writeln!(o, "{}", tr!("Téléphone    : {} ({})", "Phone        : {} ({})", s.model(), s.prop("ro.product.device")));
        let _ = writeln!(o, "Android      : {}", s.prop("ro.build.version.release"));
        let _ = writeln!(o, "{}", tr!("Version      : {}", "Version      : {}", s.prop("ro.build.version.incremental")));
        let _ = writeln!(o, "{}", tr!("Correctifs   : {}", "Patch level  : {}", s.prop("ro.build.version.security_patch")));
        let _ = writeln!(o, "Bootloader   : {}", self.lock_text());
        let _ = writeln!(o, "{}", tr!("Applis       : {} du système, {} installées, {} désactivées, {} retirées", "Apps         : {} system, {} installed, {} disabled, {} removed", s.system.len(), s.user.len(), s.disabled.len(), s.removed.len()));
        for (r, p) in &s.roles {
            let r = role(r);
            let _ = writeln!(o, "{}", tr!("En service   : {p} ({r})", "In use       : {p} ({r})"));
        }
        for g in &s.gaps {
            let _ = writeln!(o, "[!] {g}");
        }
        for g in GROUPS.into_iter().filter(|g| view.shows(*g)) {
            let l: Vec<_> = self.items.iter().filter(|i| i.group == g).collect();
            if l.is_empty() {
                continue;
            }
            let _ = writeln!(o, "\n\n=== {} ({}) ===\n{}\n", g.title(), l.len(), g.legend());
            for i in l {
                let _ = writeln!(o, "{}", line(i));
            }
        }
        let hidden: Vec<_> = GROUPS.into_iter().filter(|g| !view.shows(*g) && self.count(*g) > 0).map(|g| format!("{} ({})", g.title(), self.count(g))).collect();
        if !hidden.is_empty() {
            let _ = writeln!(o, "{}", tr!("\n\nNon détaillés : {}.", "\n\nNot detailed: {}.", hidden.join(", ")));
        }
        let _ = writeln!(o, "{}", tr!("\nListe utilisée : Universal Android Debloater Next Generation (GPL-3), {}, {} paquets.", "\nList used: Universal Android Debloater Next Generation (GPL-3), {}, {} packages.", crate::uad::show_date(&self.list_date), self.list_len));
        o
    }
}

/// Une appli dans le rapport texte.
pub fn line(i: &Item) -> String {
    let mut s = i.pkg.clone();
    if i.state != State::Active {
        s += &format!("  [{}]", i.state_text());
    }
    if !i.system {
        s += &tr!("  [origine : {}]", "  [origin: {}]", i.origin());
    }
    if !matches!(i.group, Group::Manual | Group::User) {
        s += &format!("\n    {}", summary(i));
    }
    s
}

/// Raison en une ligne : la nôtre, ou le début du texte d'UAD-NG.
pub fn summary(i: &Item) -> String {
    if !i.roles.is_empty() {
        return tr!("En service : {}.", "In use: {}.", i.roles_text());
    }
    match (&i.advice.uad, i.advice.verdict) {
        (Some((_, d)), Verdict::Uad | Verdict::System) if !d.is_empty() => {
            let d = d.split_whitespace().collect::<Vec<_>>().join(" ");
            if d.chars().count() > 110 { format!("{}…", d.chars().take(109).collect::<String>()) } else { d }
        }
        _ => i.advice.why.clone(),
    }
}
