//! `droiddiag-gui` — fenêtre du diagnostic Android (egui / eframe 0.38).
//!
//! À gauche les applis par groupe, à droite le détail
//! et, dessous, les actions préparées. Rien n'est coché d'office, rien ne part sans
//! aperçu. Toute la logique vit dans `droiddiag` ; ici, que de l'affichage.
//!   droiddiag-gui [relevé.txt] [--dir DOSSIER] [--adb PROGRAMME] [--lang fr|en]

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use droiddiag::action::{self, Event, Kind, Op, Outcome};
use droiddiag::apk;
use droiddiag::lang::{self, english, fr_en};
use droiddiag::tr;
use droiddiag::adb::{Adb, Device, Phone};
use droiddiag::install::{self, Candidate, Change, Found};
use droiddiag::report::{GROUPS, Group, Item, Report, Risk, State, View, analyse, summary};
use droiddiag::rules::{Choices, Rules};
use droiddiag::snapshot::Snapshot;
use droiddiag::store::{self, Folder, Store};
use droiddiag::uad;
use eframe::egui::{self, Color32, RichText};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

const RED: Color32 = Color32::from_rgb(225, 85, 85);
const ORANGE: Color32 = Color32::from_rgb(220, 150, 0);
/// « Retirer » : le rouge est réservé aux échecs et aux applis dangereuses.
const BLUE: Color32 = Color32::from_rgb(95, 165, 235);
const GREEN: Color32 = Color32::from_rgb(90, 180, 90);

fn send_label() -> &'static str {
    fr_en("Copier l'APK sur le téléphone", "Copy the APK to the phone")
}
fn send_hint() -> &'static str {
    fr_en("dans ses téléchargements, pour l'installer à la main quand le téléphone refuse l'installation par câble", "into its downloads, to install it by hand when the phone refuses installation by cable")
}

fn main() -> eframe::Result {
    // une valeur de --lang inconnue laisse la langue du système
    let _ = lang::start();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1150.0, 760.0]).with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    let title = title();
    eframe::run_native(&title, opts, Box::new(|cc| {
        #[cfg(target_os = "macos")]
        if let Ok(data) = std::fs::read("/System/Library/Fonts/SFNS.ttf") {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("system".into(), Arc::new(egui::FontData::from_owned(data)));
            fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "system".into());
            cc.egui_ctx.set_fonts(fonts);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = cc;
        Ok(Box::new(App::from_args()))
    }))
}

fn title() -> String {
    tr!("droiddiag {} — diagnostic et débloat d'un téléphone Android", "droiddiag {} — check and debloat an Android phone", droiddiag::VERSION)
}

/// Travail en arrière-plan : la fenêtre ne doit jamais se figer.
struct Job {
    /// Recherche discrète des téléphones : sans témoin d'attente.
    quiet: bool,
    label: String,
    started: Instant,
    rx: Receiver<Msg>,
}

enum Msg {
    Label(String),
    Devices(Result<Vec<Device>, String>),
    Read(Result<(Phone, Snapshot), String>),
    Start { n: usize, op: Op },
    Step(String),
    End(Op, Result<(), String>),
    Applied(Result<Outcome, String>),
    List(Result<Rules, String>),
    Sent(Sends),
    Apks(PathBuf, Result<Found, String>),
}

/// Dossier d'APK comparé au téléphone, et ce qui y est coché.
struct Apks {
    dir: PathBuf,
    found: Found,
    on: BTreeSet<String>,
}

impl Apks {
    /// Dans la sélection enregistrée, mais rien à faire ici : déjà à jour, ou APK absent.
    /// Enregistrer de nouveau ne doit pas les perdre.
    fn kept(&self) -> BTreeSet<String> {
        let todo = |p: &String| self.found.list.iter().any(|c| c.pkg() == p && c.change != Change::Same);
        self.found.chosen.iter().flatten().filter(|p| !todo(p)).cloned().collect()
    }
}

/// Copies d'APK déposées sur le téléphone, appli par appli.
type Sends = Vec<(String, Result<apk::Sent, String>)>;

/// Un téléphone lu, ou un relevé ouvert sans téléphone.
struct Done {
    phone: Option<Phone>,
    folder: Folder,
    choices: Choices,
    report: Report,
    /// Journal annulable le plus récent.
    undo: Option<(PathBuf, Vec<Op>)>,
}

/// Chaque action et son résultat (None : en cours).
type Lines = Vec<(Op, Option<Result<(), String>>)>;

/// Fenêtre par-dessus les autres.
enum Dialog {
    /// `first` : première opération sur ce téléphone, on rappelle la sauvegarde.
    Confirm { ops: Vec<Op>, first: bool, saved: bool, wipe: bool },
    Running { ops: Vec<Op>, n: usize, lines: Lines, step: String, stop: Arc<AtomicBool> },
    /// `since` : la fermeture attend un instant, contre un clic parti trop tôt.
    Finished { since: Instant },
    Sending { step: String, stop: Arc<AtomicBool> },
    Sent(Sends),
    /// Appli dangereuse : son nom à retaper pour la déverrouiller.
    Unlock { op: Op, why: String, typed: String },
}

/// Action préparée. Décochée, elle reste dans la liste : rien ne se perd.
#[derive(Clone, Copy)]
struct Planned {
    kind: Kind,
    on: bool,
    /// Déverrouillée par l'utilisateur.
    forced: bool,
}

#[derive(Clone)]
enum Row {
    Head(Group, usize, usize),
    Line(usize),
}

struct App {
    adb: Adb,
    started_adb: bool,
    /// Partagées avec le travail en arrière-plan : mêmes règles à l'écran et à l'action.
    rules: Arc<Rules>,
    store: Store,
    devices: Vec<Device>,
    last_look: Option<Instant>,
    /// Ouvrir tout seul l'unique téléphone, au lancement seulement.
    auto_open: bool,
    job: Option<Job>,
    done: Option<Done>,
    dialog: Option<Dialog>,
    plan: BTreeMap<String, Planned>,
    view: View,
    filter: String,
    folded: HashSet<Group>,
    sel: Option<String>,
    status: String,
    error: Option<String>,
    scroll_to_sel: bool,
    /// Le curseur est dans le filtre.
    typing: bool,
    /// « Garder » coché pendant l'affichage, enregistré juste après.
    ask_keep: Option<(String, bool)>,
    /// Copie d'APK à déposer sur le téléphone, demandée pendant l'affichage.
    ask_send: Option<String>,
    /// Dernière opération, consultable jusqu'à la suivante.
    last: Option<(Outcome, Lines)>,
    /// Dossier d'APK ouvert : gardé quand on ferme sa fenêtre, pour ne rien recocher.
    apks: Option<Apks>,
    show_apks: bool,
    /// Dossier d'APK donné au lancement.
    first_apks: Option<PathBuf>,
    show_settings: bool,
    /// Purger aussi les journaux qui servent à revenir en arrière.
    purge_all: bool,
    /// Purge demandée une première fois : `Some(vrai)` pour tous les téléphones.
    purge_sure: Option<bool>,
    /// Effacement des copies d'APK demandé une première fois : `Some(vrai)` pour toutes.
    copies_sure: Option<bool>,
    /// Part de la hauteur donnée aux actions.
    split: f32,
    split_moved: bool,
}

impl App {
    fn from_args() -> App {
        let (mut file, mut dir, mut adb, mut apks) = (None, None, None, None);
        let mut it = std::env::args_os().skip(1);
        while let Some(a) = it.next() {
            match a.to_str() {
                Some("--dir") => dir = it.next().map(PathBuf::from),
                Some("--install") => apks = it.next().map(PathBuf::from),
                // lue par `lang::start`
                Some("--lang") => drop(it.next()),
                Some("--adb") => adb = it.next().map(PathBuf::from),
                _ => file = Some(PathBuf::from(a)),
            }
        }
        let store = Store::new(dir);
        let (rules, warn) = uad::load(&store.base);
        let split = store.split();
        let mut app = App {
            adb: Adb::find(adb),
            started_adb: false,
            rules: Arc::new(rules),
            store,
            devices: Vec::new(),
            last_look: None,
            auto_open: file.is_none(),
            job: None,
            done: None,
            dialog: None,
            plan: BTreeMap::new(),
            view: View::Normal,
            filter: String::new(),
            folded: HashSet::new(),
            sel: None,
            status: warn.unwrap_or_default(),
            error: None,
            scroll_to_sel: false,
            typing: false,
            ask_keep: None,
            ask_send: None,
            last: None,
            apks: None,
            show_apks: false,
            first_apks: apks,
            show_settings: false,
            purge_all: false,
            purge_sure: None,
            copies_sure: None,
            split,
            split_moved: false,
        };
        match file {
            Some(f) => app.open_file(f),
            None => app.look(),
        }
        app
    }

    fn spawn(&mut self, quiet: bool, label: &str, work: impl FnOnce(Sender<Msg>) + Send + 'static) {
        let (tx, rx) = channel();
        std::thread::spawn(move || work(tx));
        self.job = Some(Job { quiet, label: label.into(), started: Instant::now(), rx });
    }

    fn update_list(&mut self) {
        let dir = self.store.base.clone();
        self.spawn(false, fr_en("téléchargement de la liste UAD-NG…", "downloading the UAD-NG list…"), move |tx| drop(tx.send(Msg::List(uad::update(uad::URL, &dir)))));
    }

    fn use_list(&mut self, r: Result<Rules, String>) {
        let new = match r {
            Ok(r) => Arc::new(r),
            Err(e) => {
                self.status = tr!("liste inchangée : {e}", "list unchanged: {e}");
                return;
            }
        };
        let old = std::mem::replace(&mut self.rules, new);
        let mut t = tr!("liste UAD-NG du {} : {} paquets", "UAD-NG list of {}: {} packages", uad::show_date(&self.rules.date), self.rules.len());
        if let Some(d) = &self.done {
            let l = uad::changes(&old, &self.rules, d.report.items.iter().map(|i| i.pkg.as_str()));
            t += &match l.as_slice() {
                [] => fr_en(", aucun avis changé pour ce téléphone", ", no change of advice for this phone").to_string(),
                [(p, ..)] => tr!(", un avis changé pour ce téléphone : {p}", ", one change of advice for this phone: {p}"),
                l => tr!(", {} avis changés pour ce téléphone, dont {}", ", {} changes of advice for this phone, including {}", l.len(), l[0].0),
            };
            let (phone, snap) = (d.phone.clone(), d.report.snap.clone());
            self.show(phone, snap);
        }
        self.status = t;
    }

    /// Cherche les téléphones branchés.
    fn look(&mut self) {
        let (adb, first) = (self.adb.clone(), !self.started_adb);
        self.last_look = Some(Instant::now());
        self.spawn(!first, fr_en("recherche des téléphones…", "looking for phones…"), move |tx| {
            let r = if first { adb.start() } else { Ok(()) }.and_then(|_| adb.devices());
            let _ = tx.send(Msg::Devices(r));
        });
    }

    fn open(&mut self, serial: &str) {
        let phone = self.adb.phone(serial);
        self.error = None;
        self.spawn(false, fr_en("lecture du téléphone…", "reading the phone…"), move |tx| {
            let r = phone.read(&mut |t| drop(tx.send(Msg::Label(tr!("lecture : {t}…", "reading: {t}…")))));
            let _ = tx.send(Msg::Read(r.map(|s| (phone, s))));
        });
    }

    fn open_file(&mut self, f: PathBuf) {
        match store::read(&f).and_then(|t| Snapshot::parse(&t)) {
            Ok(s) => {
                self.show(None, s);
                self.status = tr!("relevé {} : sans téléphone, rien ne peut être modifié", "saved state {}: without a phone, nothing can be changed", f.display());
            }
            Err(e) => self.error = Some(tr!("{} : {e}", "{}: {e}", f.display())),
        }
    }

    fn pick_file(&mut self) {
        if let Some(f) = rfd::FileDialog::new().set_title(fr_en("Relevé à étudier", "Saved state to study")).add_filter(fr_en("texte", "text"), &["txt"]).pick_file() {
            self.error = None;
            self.open_file(f);
        }
    }

    fn show(&mut self, phone: Option<Phone>, snap: Snapshot) {
        let serial = phone.as_ref().map_or("", |p| p.serial.as_str());
        let folder = self.store.phone(&snap, serial);
        let choices = match folder.choices() {
            Ok(c) => c,
            Err(e) => {
                // sans ses choix, l'outil pourrait proposer ce que l'utilisateur veut garder
                self.error = Some(e);
                self.done = None;
                return;
            }
        };
        let report = analyse(snap, &self.rules, &choices).with_folder(&folder, &self.rules);
        let undo = phone.as_ref().and_then(|p| action::last_undo(&folder, &p.serial, &report));
        // même téléphone : la liste préparée reste, sans ce qui est fait ou devenu impossible
        let same = self.done.as_ref().is_some_and(|d| d.folder.dir == folder.dir);
        self.plan.retain(|p, a| {
            let Some(i) = report.get(p).filter(|_| same) else { return false };
            if a.kind == Kind::Disable {
                a.kind = report.best(i);
            }
            allowed(i, a.kind).is_ok()
        });
        self.sel = self.sel.take().filter(|p| report.get(p).is_some());
        self.done = Some(Done { phone, folder, choices, report, undo });
    }

    fn close(&mut self) {
        (self.done, self.sel, self.auto_open) = (None, None, false);
        self.plan.clear();
        self.apks = None;
        self.status.clear();
        self.look();
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Some(j) = &mut self.job {
            let m = match j.rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(80));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.dialog = None;
                    self.error = Some(fr_en("le travail s'est interrompu (erreur interne) : relire le téléphone", "the work was interrupted (internal error): read the phone again").into());
                    self.done = None;
                    return;
                }
            };
            match m {
                Msg::Label(t) => j.label = t,
                Msg::Devices(r) => {
                    self.job = None;
                    match r {
                        Ok(l) => {
                            (self.started_adb, self.error) = (true, self.error.take().filter(|_| self.started_adb));
                            self.devices = l;
                            if let [d] = self.devices.as_slice()
                                && d.ready.is_ok()
                                && std::mem::take(&mut self.auto_open)
                            {
                                let s = d.serial.clone();
                                self.open(&s);
                            }
                        }
                        Err(e) => (self.error, self.started_adb, self.devices) = (Some(e), false, Vec::new()),
                    }
                }
                Msg::Read(r) => {
                    self.job = None;
                    match r {
                        Ok((p, s)) => {
                            self.show(Some(p), s);
                            if let Some(d) = self.first_apks.take() {
                                self.look_apks(d);
                            }
                        }
                        // l'ancien état disparaît aussi : sinon on le prendrait pour le nouveau
                        Err(e) => (self.error, self.done) = (Some(e), None),
                    }
                }
                Msg::List(r) => {
                    self.job = None;
                    self.use_list(r);
                }
                Msg::Start { n: k, op } => {
                    if let Some(Dialog::Running { n, lines, .. }) = &mut self.dialog {
                        *n = k;
                        lines.push((op, None));
                    }
                }
                Msg::Step(t) => {
                    if let Some(Dialog::Running { step, .. } | Dialog::Sending { step, .. }) = &mut self.dialog {
                        *step = t;
                    }
                }
                Msg::End(op, r) => {
                    if let Some(Dialog::Running { lines, .. }) = &mut self.dialog
                        && let Some(l) = lines.last_mut()
                    {
                        *l = (op, Some(r));
                    }
                    if let Some(Dialog::Running { step, .. }) = &mut self.dialog {
                        step.clear();
                    }
                }
                Msg::Apks(dir, r) => {
                    self.job = None;
                    match r {
                        Ok(f) if f.list.is_empty() && f.skipped.is_empty() => self.status = tr!("aucun APK dans {}", "no APK in {}", dir.display()),
                        Ok(found) => {
                            // même dossier : ce qui était coché le reste, sauf ce qui est fait
                            let on = match self.apks.take().filter(|a| a.dir == dir) {
                                Some(a) => a.on,
                                None => found.chosen.clone().unwrap_or_default(),
                            };
                            let todo = |p: &String| found.list.iter().any(|c| c.pkg() == p && c.change != Change::Same);
                            let on = on.into_iter().filter(todo).collect();
                            self.apks = Some(Apks { dir, found, on });
                            self.show_apks = true;
                        }
                        Err(e) => self.status = e,
                    }
                }
                Msg::Sent(l) => {
                    self.job = None;
                    self.dialog = Some(Dialog::Sent(l));
                }
                Msg::Applied(r) => {
                    self.job = None;
                    let lines = match self.dialog.take() {
                        Some(Dialog::Running { lines, .. }) => lines,
                        _ => Vec::new(),
                    };
                    match r {
                        Ok(o) => {
                            self.status = tr!("dernière opération : {}", "last operation: {}", action::count_text(&o));
                            self.last = Some((o, lines));
                            self.dialog = Some(Dialog::Finished { since: Instant::now() });
                        }
                        Err(e) => self.status = tr!("rien n'a été modifié : {e}", "nothing was changed: {e}"),
                    }
                    for a in self.plan.values_mut() {
                        a.on = false;
                    }
                    // toujours relire : l'écran doit montrer l'état réel
                    if let Some(s) = self.done.as_ref().and_then(|d| d.phone.as_ref()).map(|p| p.serial.clone()) {
                        self.open(&s);
                    }
                }
            }
            ctx.request_repaint();
        }
        // sur l'écran d'accueil, un téléphone branché apparaît tout seul
        if self.done.is_none() && self.started_adb && self.last_look.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.look();
        }
        if self.done.is_none() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.quiet)
    }

    fn apply(&mut self, ops: Vec<Op>) {
        let Some(d) = &self.done else { return };
        let Some(phone) = d.phone.clone() else { return };
        // contrôlé ici, puis de nouveau par `apply` juste avant d'agir
        if let Err(e) = action::check(&d.report, &ops) {
            self.status = e;
            return;
        }
        let (snap, folder, choices, rules) = (d.report.snap.clone(), d.folder.clone(), d.choices.clone(), self.rules.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.dialog = Some(Dialog::Running { ops: ops.clone(), n: 0, lines: Vec::new(), step: String::new(), stop: stop.clone() });
        self.spawn(false, fr_en("application…", "applying…"), move |tx| {
            let report = analyse(snap, &rules, &choices).with_folder(&folder, &rules);
            let r = action::apply(&phone, &report, &folder, &ops, true, &stop, &mut |e| {
                let _ = tx.send(match e {
                    Event::Start { n, op, .. } => Msg::Start { n, op: op.clone() },
                    Event::Step(t) => Msg::Step(t.into()),
                    Event::End { op, result } => Msg::End(op.clone(), result),
                });
            });
            let _ = tx.send(Msg::Applied(r));
        });
    }

    /// Dossier d'APK à installer : celui déjà ouvert, relu, sinon celui que l'utilisateur choisit.
    fn open_apks(&mut self, other: bool) {
        let dir = match &self.apks {
            Some(a) if !other => Some(a.dir.clone()),
            a => {
                let d = rfd::FileDialog::new().set_title(fr_en("Dossier d'APK à installer", "Folder of APKs to install"));
                a.iter().fold(d, |d, a| d.set_directory(&a.dir)).pick_folder()
            }
        };
        if let Some(d) = dir {
            self.look_apks(d);
        }
    }

    fn look_apks(&mut self, dir: PathBuf) {
        let Some(d) = &self.done else { return };
        let Some(phone) = d.phone.clone() else { return };
        let snap = d.report.snap.clone();
        self.show_apks = false;
        self.spawn(false, fr_en("lecture des APK…", "reading the APKs…"), move |tx| {
            let r = install::look(&phone, &snap, &dir, &mut |t| drop(tx.send(Msg::Label(t.into()))));
            let _ = tx.send(Msg::Apks(dir, r));
        });
    }

    fn install(&mut self, l: Vec<Candidate>) {
        let Some(d) = &self.done else { return };
        let Some(phone) = d.phone.clone() else { return };
        let (snap, folder) = (d.report.snap.clone(), d.folder.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let ops = l.iter().map(|c| Op::new(Kind::Install, c.pkg())).collect();
        self.show_apks = false;
        self.dialog = Some(Dialog::Running { ops, n: 0, lines: Vec::new(), step: String::new(), stop: stop.clone() });
        self.spawn(false, fr_en("installation…", "installing…"), move |tx| {
            let r = install::apply(&phone, &snap, &folder, &l, &stop, &mut |e| {
                let _ = tx.send(match e {
                    Event::Start { n, op, .. } => Msg::Start { n, op: op.clone() },
                    Event::Step(t) => Msg::Step(t.into()),
                    Event::End { op, result } => Msg::End(op.clone(), result),
                });
            });
            let _ = tx.send(Msg::Applied(r));
        });
    }

    /// Liste des APK d'un dossier : à cocher, avec les avertissements. Sert aussi d'aperçu.
    fn apks_window(&mut self, ctx: &egui::Context) {
        if !self.show_apks || self.dialog.is_some() || self.done.as_ref().is_none_or(|d| d.phone.is_none()) {
            return;
        }
        let Some(mut a) = self.apks.take() else { return };
        let (mut close, mut other, mut go) = (false, false, false);
        let mut send = false;
        let busy = self.busy();
        let xiaomi = self.xiaomi();
        egui::Modal::new(egui::Id::unique("apks")).show(ctx, |ui| {
            let screen = ctx.content_rect().size();
            ui.set_width((screen.x - 80.0).min(860.0));
            ui.heading(fr_en("Installer des APK", "Install APKs"));
            ui.horizontal(|ui| {
                other = ui.add_enabled(!busy, egui::Button::new(fr_en("Autre dossier…", "Other folder…"))).clicked();
                ui.add(egui::Label::new(RichText::new(a.dir.display().to_string()).weak()).truncate());
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height((screen.y - 290.0).max(120.0)).auto_shrink([false, true]).show(ui, |ui| {
                for c in &a.found.list {
                    ui.horizontal(|ui| {
                        let mut on = a.on.contains(c.pkg());
                        if ui.checkbox(&mut on, "").changed() {
                            if on { a.on.insert(c.pkg().into()) } else { a.on.remove(c.pkg()) };
                        }
                        let col = match c.change {
                            Change::New => GREEN,
                            Change::Update => BLUE,
                            Change::Older => ORANGE,
                            Change::Same | Change::Unknown => ui.visuals().weak_text_color(),
                        };
                        ui.colored_label(col, c.change.label());
                        ui.label(c.pkg());
                        ui.weak(c.versions());
                    });
                    ui.indent(("apk", c.pkg()), |ui| {
                        let b = c.app.base();
                        let n = c.app.parts.len();
                        let parts = if n > 1 { tr!(", {n} morceaux", ", {n} parts") } else { String::new() };
                        let f = b.fingerprint().unwrap_or_default();
                        ui.weak(tr!("{}{parts} · {} Mo · signature {}…", "{}{parts} · {} MB · signature {}…", file_name(&b.file), apk::mb(c.app.parts.iter().map(|p| p.bytes).sum()), f.get(..16).unwrap_or_default()))
                            .on_hover_text(tr!("{}\n\nEmpreinte SHA-256 du certificat, à comparer avec celle publiée par le projet :\n{f}", "{}\n\nSHA-256 fingerprint of the certificate, to compare with the one published by the project:\n{f}", b.file.display()));
                        for t in &c.notes {
                            warn(ui, ORANGE, t);
                        }
                    });
                }
                for p in a.found.missing() {
                    warn(ui, ORANGE, &tr!("{p} : dans la sélection enregistrée, mais son APK n'est pas dans ce dossier", "{p}: in the saved selection, but its APK is not in this folder"));
                }
                if !a.found.skipped.is_empty() {
                    ui.add_space(6.0);
                    egui::CollapsingHeader::new(tr!("Fichiers écartés ({})", "Files set aside ({})", a.found.skipped.len())).default_open(a.found.list.is_empty()).show(ui, |ui| {
                        for (f, why) in &a.found.skipped {
                            ui.add(egui::Label::new(tr!("{} : {why}", "{}: {why}", file_name(f))).wrap()).on_hover_text(f.display().to_string());
                        }
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                let todo = || a.found.list.iter().filter(|c| c.change != Change::Same).map(|c| c.pkg().to_string());
                if ui.add_enabled(todo().any(|p| !a.on.contains(&p)), egui::Button::new(fr_en("Tout cocher", "Tick all"))).on_hover_text(fr_en("sauf ce qui est déjà à jour", "except what is already up to date")).clicked() {
                    a.on.extend(todo().collect::<Vec<_>>());
                }
                if ui.add_enabled(!a.on.is_empty(), egui::Button::new(fr_en("Tout décocher", "Untick all"))).clicked() {
                    a.on.clear();
                }
                let hint = tr!("note ce qui est coché dans {}, à côté des APK : la sélection sera reprise sur un autre téléphone", "writes what is ticked to {}, next to the APKs: the selection will be used again on another phone", install::LIST);
                if ui.add_enabled(a.dir.is_dir() && !a.on.is_empty(), egui::Button::new(fr_en("Enregistrer la sélection", "Save the selection"))).on_hover_text(hint).clicked() {
                    let old = a.kept();
                    let version = |p: &str| a.found.list.iter().find(|c| c.pkg() == p).map_or(String::new(), |c| c.app.base().version.clone());
                    let l: BTreeMap<&str, String> = a.on.iter().chain(&old).map(|p| (p.as_str(), version(p))).collect();
                    self.status = match install::save_list(&a.dir, &l) {
                        Ok(f) => {
                            a.found.chosen = Some(a.on.union(&old).cloned().collect());
                            tr!("sélection enregistrée : {}", "selection saved: {}", f.display())
                        }
                        Err(e) => e,
                    };
                }
                if a.found.chosen.as_ref().is_some_and(|c| *c == a.on.union(&a.kept()).cloned().collect()) {
                    ui.weak(fr_en("sélection enregistrée", "selection saved"));
                }
            });
            ui.add_space(4.0);
            ui.label(fr_en("Garde l'écran du téléphone allumé : il peut demander d'accepter chaque installation.", "Keep the phone's screen on: it may ask you to accept each installation."));
            if xiaomi {
                ui.weak(fr_en("Xiaomi exige l'option « Installer via USB ». Sans elle, copie les APK sur le téléphone et ouvre-les un par un.", "Xiaomi requires the “Install via USB” option. Without it, copy the APKs to the phone and open them one by one."));
            }
            ui.weak(fr_en("Une nouvelle appli peut être retirée ensuite avec « Revenir en arrière ». Une mise à jour ne s'annule pas.", "A new app can be removed afterwards with “Undo”. An update cannot be undone."));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let some = !busy && !a.on.is_empty();
                go = ui.add_enabled(some, egui::Button::new(tr!("Installer ({})", "Install ({})", a.on.len()))).clicked();
                send = ui.add_enabled(some, egui::Button::new(fr_en("Copier sur le téléphone", "Copy to the phone"))).on_hover_text(send_hint()).clicked();
                close = ui.button(fr_en("Fermer", "Close")).on_hover_text(fr_en("ce qui est coché le reste", "what is ticked stays ticked")).clicked();
            });
        });
        let l: Vec<Candidate> = if go || send { a.found.list.iter().filter(|c| a.on.contains(c.pkg())).cloned().collect() } else { Vec::new() };
        self.apks = Some(a);
        if go {
            self.install(l);
        } else if send {
            self.send_apps(l);
        } else if other {
            self.open_apks(true);
        } else if close {
            self.show_apks = false;
        }
    }

    fn xiaomi(&self) -> bool {
        self.done.as_ref().is_some_and(|d| d.report.snap.prop("ro.product.manufacturer").eq_ignore_ascii_case("xiaomi"))
    }

    /// Dépose sur le téléphone des APK du dossier ouvert.
    fn send_apps(&mut self, l: Vec<Candidate>) {
        self.show_apks = false;
        self.send_with(l.into_iter().map(|c| (c.pkg().to_string(), move || c.app.to_saved())).collect());
    }

    /// Dépose des copies d'APK dans les téléchargements du téléphone.
    fn send(&mut self, l: Vec<apk::Saved>) {
        self.send_with(l.into_iter().map(|s| (s.pkg.clone(), move || Ok(s))).collect());
    }

    fn send_with(&mut self, l: Vec<(String, impl FnOnce() -> Result<apk::Saved, String> + Send + 'static)>) {
        let Some(phone) = self.done.as_ref().and_then(|d| d.phone.clone()) else { return };
        let stop = Arc::new(AtomicBool::new(false));
        self.dialog = Some(Dialog::Sending { step: String::new(), stop: stop.clone() });
        self.spawn(false, fr_en("copie vers le téléphone…", "copying to the phone…"), move |tx| {
            let mut out = Sends::new();
            for (pkg, get) in l {
                let r = if stop.load(Ordering::Relaxed) {
                    Err(fr_en("pas copiée : arrêt demandé", "not copied: stop requested").into())
                } else {
                    get().and_then(|s| apk::send(&phone, &s, &stop, &mut |t| drop(tx.send(Msg::Step(t.into())))))
                };
                out.push((pkg, r));
            }
            let _ = tx.send(Msg::Sent(out));
        });
    }

    fn keep(&mut self, pkg: &str, keep: bool) {
        let Some(d) = &mut self.done else { return };
        let mut c = d.choices.clone();
        c.set(pkg, keep);
        if let Err(e) = d.folder.save_choices(&c) {
            self.status = e;
            return;
        }
        d.report = analyse(d.report.snap.clone(), &self.rules, &c).with_folder(&d.folder, &self.rules);
        d.choices = c;
        if keep {
            self.plan.remove(pkg);
        }
        self.status = tr!("{pkg} : {}", "{pkg}: {}", if keep { fr_en("gardée", "kept") } else { fr_en("peut de nouveau être proposée", "can be proposed again") });
    }

    fn rows(&self, r: &Report) -> Vec<Row> {
        let f = self.filter.trim().to_lowercase();
        let mut out = Vec::new();
        for g in GROUPS.into_iter().filter(|g| self.view.shows(*g)) {
            let total = r.count(g);
            let l: Vec<usize> = (0..r.items.len()).filter(|&n| r.items[n].group == g && matches_filter(&r.items[n], &f)).collect();
            if l.is_empty() {
                continue;
            }
            out.push(Row::Head(g, l.len(), total));
            if !self.folded.contains(&g) {
                out.extend(l.into_iter().map(Row::Line));
            }
        }
        out
    }

    fn top(&mut self, ui: &mut egui::Ui) {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let (mut reread, mut leave, mut file, mut apks) = (None, false, false, false);
            ui.add_enabled_ui(!self.busy(), |ui| {
                ui.menu_button(fr_en("Ouvrir…", "Open…"), |ui| {
                    if ui.button(fr_en("Un autre téléphone…", "Another phone…")).clicked() {
                        leave = true;
                        ui.close();
                    }
                    if ui.button(fr_en("Un relevé enregistré…", "A saved state…")).clicked() {
                        file = true;
                        ui.close();
                    }
                });
                if let Some(p) = self.done.as_ref().and_then(|d| d.phone.as_ref())
                    && ui.button(fr_en("Relire", "Read again")).on_hover_text(fr_en("relit le téléphone", "reads the phone again")).clicked()
                {
                    reread = Some(p.serial.clone());
                }
                if self.done.as_ref().is_some_and(|d| d.phone.is_some())
                    && ui.button(fr_en("Installer des APK…", "Install APKs…")).on_hover_text(fr_en("choisir un dossier d'APK, comparer au téléphone, cocher", "choose a folder of APKs, compare with the phone, tick")).clicked()
                {
                    apks = true;
                }
            });
            if let Some(d) = &self.done {
                let s = &d.report.snap;
                ui.label(RichText::new(s.model()).strong()).on_hover_text(tr!("nom de code : {}", "code name: {}", s.prop("ro.product.device")));
                ui.label(tr!(
                    "Android {} · {} · correctifs {} · bootloader {}",
                    "Android {} · {} · patches {} · bootloader {}",
                    s.prop("ro.build.version.release"),
                    s.prop("ro.build.version.incremental"),
                    s.prop("ro.build.version.security_patch"),
                    d.report.lock_text()
                ));
                if d.phone.is_none() {
                    ui.colored_label(ORANGE, fr_en("relevé, sans téléphone", "saved state, no phone"));
                }
            }
            self.spinner(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.selectable_label(self.show_settings, fr_en("⚙ Paramètres", "⚙ Settings")).clicked() {
                    self.show_settings = !self.show_settings;
                    (self.purge_sure, self.copies_sure) = (None, None);
                }
            });
            if leave {
                self.close();
            } else if apks {
                self.open_apks(false);
            } else if file {
                self.pick_file();
            } else if let Some(s) = reread {
                self.open(&s);
            }
        });
        if let Some(d) = &self.done {
            ui.horizontal(|ui| {
                ui.label(fr_en("Montrer :", "Show:"));
                ui.selectable_value(&mut self.view, View::Normal, fr_en("l'essentiel", "essentials")).on_hover_text(fr_en("ce qui appelle une décision, et ce qui est déjà fait", "what needs a decision, and what is already done"));
                ui.selectable_value(&mut self.view, View::Proposed, fr_en("les propositions", "proposals")).on_hover_text(fr_en("premier et deuxième lot", "first and second batch"));
                ui.selectable_value(&mut self.view, View::All, fr_en("tout", "everything")).on_hover_text(fr_en("applis du système comprises", "including system apps"));
                ui.separator();
                let n = d.report.count(Group::First) + d.report.count(Group::Second);
                ui.label(tr!("{n} proposées sur {} applis", "{n} proposed out of {} apps", d.report.items.len()));
                ui.weak(tr!("· {} désactivées ou retirées", "· {} disabled or removed", d.report.count(Group::Off)));
            });
            for g in &d.report.snap.gaps {
                ui.colored_label(ORANGE, format!("[!] {g}"));
            }
        }
        ui.add_space(3.0);
    }

    fn spinner(&self, ui: &mut egui::Ui) {
        if let Some(j) = self.job.as_ref().filter(|j| !j.quiet && j.started.elapsed().as_secs_f32() > 0.4) {
            ui.add(egui::Spinner::new());
            ui.label(&j.label);
        }
    }

    fn list(&mut self, ui: &mut egui::Ui, d: &Done, rows: &[Row]) {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(fr_en("Filtre :", "Filter:"));
            let w = ui.available_width() - 32.0;
            let edit = egui::TextEdit::singleline(&mut self.filter).desired_width(w).hint_text(fr_en("nom ou raison…", "name or reason…"));
            self.typing = ui.add(edit).has_focus();
            if ui.button("x").on_hover_text(fr_en("effacer le filtre", "clear the filter")).clicked() {
                self.filter.clear();
            }
        });
        ui.separator();
        if rows.is_empty() {
            ui.weak(if self.filter.trim().is_empty() { fr_en("rien à montrer ici", "nothing to show here") } else { fr_en("rien ne correspond au filtre", "nothing matches the filter") });
        }
        let row_h = ui.spacing().interact_size.y;
        let mut area = egui::ScrollArea::vertical().id_salt("lignes").auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_sel)
            && let Some(n) = rows.iter().position(|x| matches!(x, Row::Line(k) if Some(&d.report.items[*k].pkg) == self.sel.as_ref()))
        {
            area = area.vertical_scroll_offset(((n as f32 + 0.5) * (row_h + ui.spacing().item_spacing.y) - ui.available_height() / 2.0).max(0.0));
        }
        let live = d.phone.is_some();
        area.show_rows(ui, row_h, rows.len(), |ui, range| {
            for row in &rows[range] {
                match row {
                    Row::Head(g, n, total) => self.head(ui, d, *g, *n, *total),
                    Row::Line(k) => self.line(ui, &d.report, &d.report.items[*k], live),
                }
            }
        });
    }

    fn head(&mut self, ui: &mut egui::Ui, d: &Done, g: Group, n: usize, total: usize) {
        ui.horizontal(|ui| {
            let mut toggle = ui.small_button(if self.folded.contains(&g) { "[+]" } else { "[-]" }).clicked();
            let count = if n == total { total.to_string() } else { tr!("{n} sur {total}", "{n} of {total}") };
            let t = RichText::new(format!("{} ({count})", g.title())).strong();
            toggle |= ui.add(egui::Label::new(t).sense(egui::Sense::click())).on_hover_text(g.legend()).clicked();
            if toggle && !self.folded.remove(&g) {
                self.folded.insert(g);
            }
            // seuls les lots vérifiés se cochent d'un coup
            if d.phone.is_some() && matches!(g, Group::First | Group::Second) {
                let l: Vec<&Item> = d.report.items.iter().filter(|i| i.group == g && i.can_disable().is_ok()).collect();
                let all = l.iter().all(|i| self.planned(&i.pkg));
                if ui.small_button(if all { fr_en("tout décocher", "untick all") } else { fr_en("tout cocher", "tick all") }).clicked() {
                    for i in l {
                        self.tick(i, d.report.best(i), !all);
                    }
                }
            }
        });
    }

    fn line(&mut self, ui: &mut egui::Ui, r: &Report, i: &Item, live: bool) {
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let (kind, allowed) = match i.state {
                State::Active => (r.best(i), i.can_disable()),
                _ => (Kind::Restore, i.can_restore()),
            };
            let allowed = if live { allowed } else { Err(fr_en("brancher le téléphone pour agir", "connect the phone to act").into()) };
            let mut on = self.planned(&i.pkg);
            let cb = ui.add_enabled(allowed.is_ok(), egui::Checkbox::without_text(&mut on));
            let cb = match &allowed {
                Ok(()) if kind != Kind::Restore && !i.risk().text().is_empty() => cb.on_hover_text(tr!("{} : {}", "{}: {}", kind.label(), i.risk().text())),
                Ok(()) => cb.on_hover_text(kind.label()),
                Err(e) => cb.on_disabled_hover_text(e),
            };
            if cb.changed() {
                self.tick(i, kind, on);
            }
            let sel = self.sel.as_deref() == Some(&i.pkg);
            let text = if sel { Color32::WHITE } else if ui.visuals().dark_mode { Color32::WHITE } else { Color32::BLACK };
            let font = egui::TextStyle::Body.resolve(ui.style());
            let mut job = egui::text::LayoutJob::default();
            let fmt = |c| egui::TextFormat { font_id: font.clone(), color: c, ..Default::default() };
            job.append(&i.pkg, 0.0, fmt(text));
            job.append(&summary(i), 12.0, fmt(text));
            if row_button(ui, sel, job).clicked() {
                self.sel = Some(i.pkg.clone());
            }
        });
    }

    fn detail(&mut self, ui: &mut egui::Ui, d: &Done) {
        let Some(i) = self.sel.as_deref().and_then(|p| d.report.get(p)) else {
            ui.heading(fr_en("Détail", "Details"));
            ui.label(fr_en("Choisis une appli à gauche (clic, ou flèches ↑ ↓).", "Choose an app on the left (click, or ↑ ↓ keys)."));
            ui.weak(fr_en("Coche ce que tu veux changer. Rien n'est coché d'avance, et rien ne part sans aperçu.", "Tick what you want to change. Nothing is ticked in advance, and nothing happens without a preview."));
            return;
        };
        let live = d.phone.is_some();
        egui::ScrollArea::vertical().id_salt("detail").auto_shrink([false, false]).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(&i.pkg).heading()).wrap());
            ui.weak(tr!("{} : {}", "{}: {}", i.group.title(), i.group.legend()));
            ui.add_space(6.0);
            ui.add(egui::Label::new(&i.advice.why).wrap());
            if !i.roles.is_empty() {
                ui.colored_label(ORANGE, tr!("En service comme : {}", "In use as: {}", i.roles_text()));
            }
            ui.add_space(6.0);
            let mut fields = vec![(fr_en("État", "State"), i.state_text().to_string()), (fr_en("Origine", "Origin"), i.origin())];
            if let Some((r, _)) = &i.advice.uad {
                fields.push((fr_en("Avis d'UAD-NG", "UAD-NG advice"), uad_word(r).into()));
            }
            grid(ui, &i.pkg, &fields);
            ui.add_space(8.0);
            if i.state == State::Active {
                // l'outil prévient, l'utilisateur décide
                match i.risk() {
                    Risk::Danger(t) if t != i.advice.why => warn(ui, RED, &t),
                    Risk::Danger(_) => warn(ui, RED, fr_en("Le téléphone peut ne plus démarrer. À déverrouiller d'abord.", "The phone may no longer start. Unlock it first.")),
                    Risk::Warn(t) => warn(ui, ORANGE, &t),
                    Risk::Note(_) | Risk::None => {}
                }
                // inutile de proposer ce que ce téléphone refuse toujours
                if d.report.best(i) == Kind::Disable {
                    self.plan_box(ui, i, Kind::Disable, live, fr_en("Désactiver", "Disable"), fr_en("l'appli et ses données restent sur le téléphone", "the app and its data stay on the phone"));
                }
                self.uninstall_box(ui, d, i, live);
                let mut kept = i.kept;
                let can_keep = i.kept || matches!(i.group, Group::First | Group::Second | Group::Choice | Group::Uad);
                if can_keep && ui.checkbox(&mut kept, fr_en("Garder", "Keep")).on_hover_text(fr_en("ne plus la proposer sur ce téléphone", "no longer propose it on this phone")).changed() {
                    self.ask_keep = Some((i.pkg.clone(), kept));
                }
            } else {
                if let Some(t) = i.restore_note() {
                    warn(ui, ORANGE, t);
                }
                self.plan_box(ui, i, Kind::Restore, live, fr_en("Remettre en service", "Put back in use"), "");
                if i.state == State::Removed && i.saved {
                    let b = ui.add_enabled(live && !self.busy(), egui::Button::new(send_label())).on_hover_text(send_hint());
                    if b.clicked() {
                        self.ask_send = Some(i.pkg.clone());
                    }
                }
                if i.state == State::Disabled {
                    self.uninstall_box(ui, d, i, live);
                }
            }
            if let Some((_, t)) = i.advice.uad.as_ref().filter(|(_, t)| !t.is_empty()) {
                ui.add_space(8.0);
                ui.label(RichText::new(fr_en("Texte d'UAD-NG (en anglais)", "UAD-NG text")).strong());
                ui.add(egui::Label::new(t).wrap().selectable(true));
            }
            ui.add_space(8.0);
            if ui.button(fr_en("Copier le nom", "Copy the name")).clicked() {
                ui.ctx().copy_text(i.pkg.clone());
                self.status = fr_en("nom copié", "name copied").into();
            }
        });
    }

    fn planned(&self, pkg: &str) -> bool {
        self.plan.get(pkg).is_some_and(|a| a.on)
    }

    fn tick(&mut self, i: &Item, kind: Kind, on: bool) {
        let forced = self.plan.get(&i.pkg).is_some_and(|a| a.forced);
        if on && kind != Kind::Restore && i.risk().danger() && !forced {
            let op = Op { forced: true, ..Op::new(kind, &i.pkg) };
            self.dialog = Some(Dialog::Unlock { op, why: i.risk().text().into(), typed: String::new() });
        } else if on {
            self.plan.insert(i.pkg.clone(), Planned { kind, on, forced });
        } else if let Some(a) = self.plan.get_mut(&i.pkg) {
            a.on = false;
        }
    }

    fn uninstall_box(&mut self, ui: &mut egui::Ui, d: &Done, i: &Item, live: bool) {
        let (label, hint) = if !i.system {
            (fr_en("Retirer, en gardant une copie de l'APK sur l'ordinateur", "Remove, keeping a copy of the APK on the computer"), fr_en("la copie sert à la remettre ; ses données sont gardées, sauf si tu demandes l'inverse dans l'aperçu", "the copy is used to restore it; its data is kept, unless you ask otherwise in the preview"))
        } else if d.report.locked {
            (fr_en("Retirer", "Remove"), fr_en("l'appli peut être remise, ses données sont gardées", "the app can be restored, its data is kept"))
        } else {
            (fr_en("Retirer, si la désactivation est refusée", "Remove, if disabling is refused"), fr_en("l'appli peut être remise, ses données sont gardées", "the app can be restored, its data is kept"))
        };
        self.plan_box(ui, i, Kind::Uninstall, live, label, hint);
    }

    fn plan_box(&mut self, ui: &mut egui::Ui, i: &Item, kind: Kind, live: bool, label: &str, hint: &str) {
        let mut on = self.plan.get(&i.pkg).is_some_and(|a| a.on && a.kind == kind);
        let r = ui.add_enabled(live, egui::Checkbox::new(&mut on, label));
        if !hint.is_empty() {
            r.clone().on_hover_text(hint);
        }
        if r.changed() {
            self.tick(i, kind, on);
        }
    }

    fn actions(&mut self, ui: &mut egui::Ui, d: &Done) {
        // garde sa hauteur même vide
        ui.set_min_height(ui.available_height());
        ui.add_space(4.0);
        let first = !d.folder.used();
        let ops: Vec<Op> = self.plan.iter().filter(|(_, a)| a.on).map(|(p, a)| Op { forced: a.forced, ..Op::new(a.kind, p) }).collect();
        let problem = action::check(&d.report, &ops).err();
        ui.horizontal_wrapped(|ui| {
            let n = self.plan.values().filter(|a| a.on).count();
            ui.label(RichText::new(fr_en("Actions préparées", "Planned actions")).strong());
            ui.label(tr!("{n} cochée(s) sur {}", "{n} ticked out of {}", self.plan.len()));
            let ready = d.phone.is_some() && !self.busy();
            if ui.add_enabled(ready && n > 0 && problem.is_none(), egui::Button::new(fr_en("Appliquer…", "Apply…"))).on_hover_text(fr_en("montre d'abord un aperçu", "shows a preview first")).clicked() {
                self.dialog = Some(Dialog::Confirm { ops: ops.clone(), first, saved: false, wipe: false });
            }
            let all = self.plan.values().all(|a| a.on || a.forced);
            if ui.add_enabled(!self.plan.is_empty() && !all, egui::Button::new(fr_en("Tout cocher", "Tick all"))).clicked() {
                self.plan.values_mut().filter(|a| !a.forced).for_each(|a| a.on = true);
            }
            if ui.add_enabled(n > 0, egui::Button::new(fr_en("Tout décocher", "Untick all"))).on_hover_text(fr_en("les applis restent dans la liste", "the apps stay in the list")).clicked() {
                self.plan.values_mut().for_each(|a| a.on = false);
            }
            if ui.add_enabled(!self.plan.is_empty(), egui::Button::new(fr_en("Vider", "Clear"))).on_hover_text(fr_en("enlève tout de cette liste, sans toucher au téléphone", "takes everything off this list, without touching the phone")).clicked() {
                self.plan.clear();
            }
            let to_remove = |p: &String, a: &Planned| a.on && a.kind == Kind::Disable && d.report.get(p).is_some_and(|i| i.can_uninstall().is_ok());
            if self.plan.iter().any(|(p, a)| to_remove(p, a))
                && ui.button(fr_en("Retirer plutôt", "Remove instead")).on_hover_text(fr_en("passe de « désactiver » à « retirer » tout ce qui est coché", "switches everything ticked from “disable” to “remove”")).clicked()
            {
                self.plan.iter_mut().filter(|(p, a)| to_remove(p, a)).for_each(|(_, a)| a.kind = Kind::Uninstall);
            }
            ui.separator();
            if self.last.is_some() && ui.button(fr_en("Dernier résultat…", "Last result…")).on_hover_text(fr_en("ce que la dernière opération a fait, appli par appli", "what the last operation did, app by app")).clicked() {
                self.dialog = Some(Dialog::Finished { since: Instant::now() });
            }
            let b = ui.add_enabled(ready && d.undo.is_some(), egui::Button::new(fr_en("Revenir en arrière…", "Undo…")));
            let b = b.on_hover_text(d.undo.as_ref().map_or(String::new(), |(j, l)| tr!("annule la dernière opération : {} appli(s), {}", "undoes the last operation: {} app(s), {}", l.len(), file_name(j))));
            if b.on_disabled_hover_text(fr_en("rien à annuler sur ce téléphone", "nothing to undo on this phone")).clicked()
                && let Some((_, ops)) = &d.undo
            {
                self.dialog = Some(Dialog::Confirm { ops: ops.clone(), first: false, saved: false, wipe: false });
            }
        });
        if let Some(e) = &problem {
            warn(ui, RED, e);
        }
        ui.separator();
        if self.plan.is_empty() {
            ui.weak(fr_en("Aucune. Coche des applis dans la liste de gauche.", "None. Tick apps in the list on the left."));
            return;
        }
        let mut drop_one = None;
        egui::ScrollArea::vertical().id_salt("actions").auto_shrink([false, false]).show(ui, |ui| {
            for (p, a) in &mut self.plan {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut a.on, "");
                    let c = if a.on { kind_color(a.kind) } else { ui.visuals().weak_text_color() };
                    let kinds = d.report.get(p).map_or(Vec::new(), |i| kinds(&d.report, i));
                    if kinds.len() > 1 {
                        let text = RichText::new(a.kind.label()).color(c);
                        egui::ComboBox::from_id_salt(("action", p)).width(90.0).selected_text(text).show_ui(ui, |ui| {
                            for k in kinds {
                                ui.selectable_value(&mut a.kind, k, k.label());
                            }
                        });
                    } else {
                        ui.colored_label(c, a.kind.label());
                    }
                    if ui.small_button("x").on_hover_text(fr_en("enlever de cette liste", "take off this list")).clicked() {
                        drop_one = Some(p.clone());
                    }
                    let name = if a.on { RichText::new(p) } else { RichText::new(p).weak() };
                    if ui.add(egui::Label::new(name).truncate().sense(egui::Sense::click())).on_hover_text(fr_en("voir le détail", "see the details")).clicked() {
                        self.sel = Some(p.clone());
                    }
                });
            }
        });
        if let Some(p) = drop_one {
            self.plan.remove(&p);
        }
    }

    fn bottom(&mut self, ui: &mut egui::Ui, d: &Done) {
        ui.horizontal(|ui| {
            ui.label(fr_en("Rapport :", "Report:"));
            if ui.button(fr_en("Enregistrer", "Save")).on_hover_text(fr_en("ce qui est affiché en ce moment (essentiel, propositions ou tout), sans le filtre", "what is shown right now (essentials, proposals or everything), without the filter")).clicked() {
                self.status = match d.folder.save_report(&d.report.to_text(self.view)) {
                    Ok(p) => tr!("rapport écrit : {}", "report written: {}", p.display()),
                    Err(e) => e,
                };
            }
            if ui.button(fr_en("Copier", "Copy")).on_hover_text(fr_en("pour le coller sur un forum", "to paste it on a forum")).clicked() {
                ui.ctx().copy_text(d.report.to_text(self.view));
                self.status = fr_en("rapport copié", "report copied").into();
            }
            if ui.button(fr_en("Dossier", "Folder")).on_hover_text(tr!("rapports, journaux et choix : {}", "reports, journals and choices: {}", d.folder.dir.display())).clicked() {
                self.status = open_folder(&d.folder.dir).err().unwrap_or_default();
            }
            ui.separator();
            ui.add(egui::Label::new(&self.status).truncate()).on_hover_text(&self.status);
        });
    }

    /// Écran d'accueil : téléphones branchés, ou quoi faire s'il n'y en a pas.
    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        if let Some(e) = &self.error {
            ui.add(egui::Label::new(RichText::new(tr!("erreur : {e}", "error: {e}")).color(RED)).wrap());
            ui.add_space(10.0);
        }
        if self.busy() {
            return;
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
            ui.add_space(10.0);
        }
        let mut go = None;
        if self.devices.is_empty() {
            ui.heading(fr_en("Aucun téléphone trouvé", "No phone found"));
            ui.label(fr_en("Sur le téléphone :", "On the phone:"));
            ui.label(fr_en("  1. Paramètres > À propos du téléphone : appuyer 7 fois sur le numéro de version (sur Xiaomi, la version MIUI ou HyperOS).", "  1. Settings > About phone: tap the build number 7 times (on Xiaomi, the MIUI or HyperOS version)."));
            ui.label(fr_en("  2. Options pour les développeurs : activer « Débogage USB ».", "  2. Developer options: turn on “USB debugging”."));
            ui.label(fr_en("  3. Brancher le câble, déverrouiller l'écran et accepter la demande.", "  3. Plug in the cable, unlock the screen and accept the request."));
            ui.weak(fr_en("Toujours rien : essayer un autre câble, puis le mode « Transfert de fichiers ».", "Still nothing: try another cable, then the “File transfer” mode."));
        } else {
            ui.heading(fr_en("Téléphones branchés", "Connected phones"));
            for d in &self.devices {
                ui.horizontal(|ui| {
                    let name = if d.model.is_empty() { d.serial.clone() } else { format!("{}  ({})", d.model, d.serial) };
                    if ui.add_enabled(d.ready.is_ok(), egui::Button::new(name)).clicked() {
                        go = Some(d.serial.clone());
                    }
                    if let Err(e) = &d.ready {
                        ui.colored_label(ORANGE, e);
                    }
                });
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(fr_en("Chercher de nouveau", "Look again")).clicked() {
                (self.error, self.started_adb) = (None, false);
                self.look();
            }
            if ui.button(fr_en("Ouvrir un relevé…", "Open a saved state…")).on_hover_text(fr_en("étudier un relevé enregistré, sans téléphone", "study a saved state, without a phone")).clicked() {
                self.pick_file();
            }
        });
        if let Some(s) = go {
            self.open(&s);
        }
    }

    /// Retient la hauteur choisie à la souris, une fois le bouton relâché.
    fn follow_split(&mut self, ui: &egui::Ui, got: f32) {
        let down = ui.input(|i| i.pointer.primary_down());
        if down && (got - self.split).abs() > 0.01 {
            (self.split, self.split_moved) = (got.clamp(0.2, 0.85), true);
        } else if !down && std::mem::take(&mut self.split_moved)
            && let Err(e) = self.store.save_split(self.split)
        {
            self.status = e;
        }
    }

    /// Fenêtre « Paramètres ».
    fn settings(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let (mut open, mut list, mut show) = (true, false, false);
        let mut purge: Option<bool> = None;
        let mut speak: Option<bool> = None;
        let mut drop_copies: Option<Vec<apk::Saved>> = None;
        let busy = self.busy();
        egui::Window::new(fr_en("⚙ Paramètres", "⚙ Settings")).open(&mut open).collapsible(false).resizable(false).anchor(egui::Align2::RIGHT_TOP, [-8.0, 34.0]).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(fr_en("Langue", "Language")).strong());
                for (en, name) in [(false, "Français"), (true, "English")] {
                    if ui.add_enabled(!busy, egui::Button::selectable(english() == en, name)).clicked() {
                        speak = Some(en);
                    }
                }
            });
            ui.separator();
            ui.label(RichText::new(fr_en("Données", "Data")).strong());
            ui.add(egui::Label::new(self.store.base.display().to_string()).wrap());
            show = ui.button(fr_en("Ouvrir le dossier", "Open the folder")).clicked();
            ui.separator();
            ui.label(RichText::new(fr_en("Journaux", "Journals")).strong());
            ui.weak(fr_en("Les choix et les rapports ne sont pas effacés.", "Choices and reports are not deleted."));
            if ui.checkbox(&mut self.purge_all, fr_en("effacer aussi ceux qui servent à revenir en arrière", "also delete those needed to undo")).changed() {
                self.purge_sure = None;
            }
            if self.purge_all {
                warn(ui, ORANGE, fr_en("« Revenir en arrière… » sera perdu. Les applis pourront toujours être remises une par une.", "“Undo…” will be lost. Apps can still be restored one by one."));
            }
            let mut row = |ui: &mut egui::Ui, name: &str, l: Vec<PathBuf>, all: bool| {
                ui.horizontal(|ui| {
                    let kb = l.iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum::<u64>().div_ceil(1024);
                    ui.label(tr!("{name} : {} fichier(s), {kb} Ko", "{name}: {} file(s), {kb} KB", l.len()));
                    if self.purge_sure == Some(all) {
                        if ui.button(RichText::new(fr_en("Confirmer", "Confirm")).color(RED)).clicked() {
                            purge = Some(all);
                        }
                        if ui.button(fr_en("Annuler", "Cancel")).clicked() {
                            self.purge_sure = None;
                        }
                    } else if ui.add_enabled(!busy && !l.is_empty(), egui::Button::new(fr_en("Purger…", "Delete…"))).clicked() {
                        self.purge_sure = Some(all);
                    }
                });
            };
            if let Some(d) = self.done.as_ref().filter(|d| d.phone.is_some()) {
                row(ui, fr_en("Ce téléphone", "This phone"), d.folder.old_logs(self.purge_all), false);
            }
            let every = self.store.folders().iter().flat_map(|f| f.old_logs(self.purge_all)).collect();
            row(ui, fr_en("Tous les téléphones", "All phones"), every, true);
            ui.separator();
            ui.label(RichText::new(fr_en("Copies d'APK", "APK copies")).strong());
            let copies: Vec<apk::Saved> = self.store.folders().iter().flat_map(apk::saved).collect();
            let size = apk::mb(copies.iter().map(|s| s.bytes).sum());
            ui.label(tr!("{} appli(s), {size} Mo : servent à remettre les applis ordinaires retirées.", "{} app(s), {size} MB: used to restore the ordinary apps you removed.", copies.len()));
            // celles d'un téléphone absent peuvent encore servir : on ne sait pas
            let known = self.done.as_ref().filter(|d| d.phone.is_some());
            let back: Vec<apk::Saved> = known.map_or(Vec::new(), |d| apk::saved(&d.folder).into_iter().filter(|s| d.report.get(&s.pkg).is_some_and(|i| i.state != State::Removed)).collect());
            ui.horizontal(|ui| {
                for (all, name, l) in [(false, fr_en("Effacer les inutiles…", "Delete the unneeded ones…"), &back), (true, fr_en("Tout effacer…", "Delete all…"), &copies)] {
                    if self.copies_sure == Some(all) {
                        if ui.button(RichText::new(tr!("Confirmer ({})", "Confirm ({})", l.len())).color(RED)).clicked() {
                            drop_copies = Some(l.clone());
                        }
                        if ui.button(fr_en("Annuler", "Cancel")).clicked() {
                            self.copies_sure = None;
                        }
                    } else if ui.add_enabled(!busy && !l.is_empty(), egui::Button::new(name)).clicked() {
                        self.copies_sure = Some(all);
                    }
                }
            });
            if self.copies_sure == Some(true) {
                warn(ui, ORANGE, fr_en("Les applis ordinaires encore retirées ne pourront plus être remises par l'outil.", "This tool will no longer be able to restore the ordinary apps that are still removed."));
            } else {
                ui.weak(fr_en("« Inutiles » : l'appli est de nouveau sur le téléphone branché.", "“Unneeded”: the app is back on the connected phone."));
            }
            ui.separator();
            ui.label(RichText::new(fr_en("Liste UAD-NG", "UAD-NG list")).strong());
            ui.horizontal(|ui| {
                ui.label(tr!("du {}, {} paquets", "of {}, {} packages", uad::show_date(&self.rules.date), self.rules.len()));
                list = ui.add_enabled(!busy, egui::Button::new(fr_en("Mettre à jour", "Update"))).on_hover_text(fr_en("télécharge la dernière liste depuis GitHub ; sans internet, celle-ci reste en service", "downloads the latest list from GitHub; without internet, this one stays in use")).clicked();
            });
        });
        self.show_settings = open;
        if let Some(en) = speak.filter(|en| *en != english()) {
            lang::set(en);
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title()));
            self.status = self.store.save_setting("lang", if en { "en" } else { "fr" }).err().unwrap_or_default();
            // les avis des applis sont écrits dans la langue de leur lecture
            if let Some(d) = self.done.take() {
                let (phone, snap) = (d.phone.clone(), d.report.snap.clone());
                self.done = Some(d);
                self.show(phone, snap);
            }
        }
        if show {
            self.status = open_folder(&self.store.base).err().unwrap_or_default();
        }
        if let Some(l) = drop_copies {
            self.copies_sure = None;
            let r: Result<Vec<()>, String> = l.iter().map(apk::delete).collect();
            self.status = r.map_or_else(|e| e, |l| tr!("{} copie(s) d'APK effacée(s)", "{} APK copy(ies) deleted", l.len()));
            if let Some(d) = self.done.take() {
                let (phone, snap) = (d.phone.clone(), d.report.snap.clone());
                self.done = Some(d);
                self.show(phone, snap);
            }
        }
        if let Some(all) = purge {
            self.purge(all);
        }
        if list {
            self.update_list();
        }
    }

    fn purge(&mut self, every: bool) {
        self.purge_sure = None;
        let l = if every { self.store.folders() } else { self.done.iter().map(|d| d.folder.clone()).collect() };
        let r: Result<Vec<usize>, String> = l.iter().map(|f| f.purge(self.purge_all)).collect();
        self.status = r.map_or_else(|e| e, |n| tr!("{} fichier(s) effacé(s)", "{} file(s) deleted", n.iter().sum::<usize>()));
        if let Some(d) = &mut self.done {
            d.undo = d.phone.as_ref().and_then(|p| action::last_undo(&d.folder, &p.serial, &d.report));
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dlg) = self.dialog.take() else { return };
        let mut close = false;
        let mut next: Option<Vec<Op>> = None;
        let mut unlock: Option<Op> = None;
        let mut bare: Option<Vec<Op>> = None;
        let mut send: Option<Vec<apk::Saved>> = None;
        let mut reread = false;
        // installations refusées par câble : l'APK est toujours dans le dossier
        let apps: Vec<Candidate> = match (&dlg, &self.last, &self.apks) {
            (Dialog::Finished { .. }, Some((o, _)), Some(a)) => {
                let bad = |p: &str| o.refused.iter().any(|(x, e)| x.kind == Kind::Install && x.pkg == p && install::cable_refused(e));
                a.found.list.iter().filter(|c| bad(c.pkg())).cloned().collect()
            }
            _ => Vec::new(),
        };
        let mut send_apps = false;
        let busy = self.busy();
        // remises refusées dont l'APK est ici : il reste l'installation à la main
        let by_hand: Vec<apk::Saved> = match (&dlg, &self.last, &self.done) {
            (Dialog::Finished { .. }, Some((o, _)), Some(d)) => {
                let bad = |p: &str| o.refused.iter().any(|(x, _)| x.kind == Kind::Restore && x.pkg == p) && d.report.get(p).is_some_and(|i| i.state == State::Removed);
                if o.refused.iter().any(|(x, _)| x.kind == Kind::Restore) { apk::saved(&d.folder).into_iter().filter(|s| bad(&s.pkg)).collect() } else { Vec::new() }
            }
            _ => Vec::new(),
        };
        let item = |p: &str| self.done.as_ref().and_then(|d| d.report.get(p));
        let system = |p: &str| item(p).is_none_or(|i| i.system);
        let removed = |p: &str| item(p).is_some_and(|i| i.state == State::Removed);
        let xiaomi = self.xiaomi();
        let note = |o: &Op| {
            let Some(i) = self.done.as_ref().and_then(|d| d.report.get(&o.pkg)) else { return (String::new(), ORANGE) };
            match i.risk() {
                _ if o.kind == Kind::Restore => (i.restore_note().unwrap_or_default().to_string(), ORANGE),
                Risk::Danger(t) => (tr!("{t} Le téléphone peut ne plus démarrer.", "{t} The phone may no longer start."), RED),
                _ if o.bare => (fr_en("sans copie : l'outil ne pourra pas la remettre", "without a copy: this tool will not be able to restore it").into(), RED),
                Risk::Warn(t) => (t, ORANGE),
                Risk::Note(_) | Risk::None => (String::new(), ORANGE),
            }
        };
        egui::Modal::new(egui::Id::unique("dialogue")).show(ctx, |ui| {
            ui.set_width(620.0);
            match &mut dlg {
                Dialog::Confirm { ops, first, saved, wipe } => {
                    ui.heading(tr!("Aperçu : {} action(s)", "Preview: {} action(s)", ops.len()));
                    ui.add_space(4.0);
                    op_list(ui, false, ops.iter().map(|o| { let (t, c) = note(o); (o, t, c) }));
                    if ops.iter().any(|o| o.forced && o.kind != Kind::Restore) {
                        ui.label(fr_en("Noté dans un journal. Réversible seulement tant que le téléphone démarre.", "Written to a journal. Reversible only as long as the phone starts."));
                    } else if ops.iter().any(|o| o.bare) || *wipe {
                        ui.label(fr_en("Noté dans un journal, mais pas entièrement réversible.", "Written to a journal, but not fully reversible."));
                    } else if ops.iter().any(|o| o.kind != Kind::Restore) {
                        ui.label(fr_en("Tout est réversible, et noté dans un journal.", "Everything is reversible, and written to a journal."));
                    }
                    let plain = |k: Kind| ops.iter().filter(|o| o.kind == k && !system(&o.pkg)).count();
                    if plain(Kind::Uninstall) > 0 {
                        if ops.iter().any(|o| !o.bare && o.kind == Kind::Uninstall && !system(&o.pkg)) {
                            ui.label(tr!("{} appli(s) ordinaire(s) à retirer : leur APK est d'abord copié sur l'ordinateur. Si la copie échoue, l'appli reste en place.", "{} ordinary app(s) to remove: the APK is first copied to the computer. If the copy fails, the app stays in place.", plain(Kind::Uninstall)));
                            if xiaomi {
                                ui.weak(fr_en("Pour les remettre, un Xiaomi demandera l'option « Installer via USB », qui exige une carte SIM et un compte Mi.", "To restore them, a Xiaomi phone will require the “Install via USB” option, which needs a SIM card and a Mi account."));
                            }
                        }
                        ui.checkbox(wipe, fr_en("Effacer aussi leurs données (définitif)", "Also erase their data (for good)"));
                    }
                    if ops.iter().any(|o| o.kind == Kind::Restore && removed(&o.pkg) && !system(&o.pkg)) {
                        ui.label(fr_en("Garde l'écran du téléphone allumé : il peut demander d'accepter l'installation.", "Keep the phone's screen on: it may ask you to accept the installation."));
                    }
                    if *first {
                        ui.checkbox(saved, fr_en("Photos, contacts et messages de ce téléphone sont sauvegardés", "The photos, contacts and messages of this phone are backed up"));
                    }
                    if ops.iter().any(|o| o.kind == Kind::Disable) && !self.done.as_ref().is_some_and(|d| d.report.locked) {
                        ui.weak(fr_en("Si le téléphone interdit de désactiver une appli du système, elle sera retirée à la place.", "If the phone forbids disabling a system app, it will be removed instead."));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(*saved || !*first, egui::Button::new(fr_en("Appliquer", "Apply"))).clicked() {
                            next = Some(ops.iter().map(|o| Op { wipe: *wipe && !system(&o.pkg), ..o.clone() }).collect());
                        }
                        close = ui.button(fr_en("Annuler", "Cancel")).clicked();
                    });
                }
                Dialog::Unlock { op, why, typed } => {
                    ui.heading(fr_en("Appli dangereuse", "Dangerous app"));
                    ui.label(RichText::new(&op.pkg).strong());
                    warn(ui, RED, why);
                    ui.label(fr_en("Si le téléphone ne démarre plus, l'annulation risque d'être impossible : il ne resterait que la réinitialisation, qui efface tout.", "If the phone no longer starts, undoing may be impossible: only a factory reset would remain, and it erases everything."));
                    ui.label(fr_en("Elle s'applique seule, suivie d'un redémarrage. C'est toi qui décides.", "It is applied alone, followed by a reboot. It is your call."));
                    ui.add_space(6.0);
                    ui.label(fr_en("Pour la déverrouiller, retape son nom :", "To unlock it, type its name:"));
                    ui.add(egui::TextEdit::singleline(typed).desired_width(f32::INFINITY)).request_focus();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(typed.trim() == op.pkg, egui::Button::new(fr_en("Déverrouiller", "Unlock"))).clicked() {
                            unlock = Some(op.clone());
                        }
                        close = ui.button(fr_en("Annuler", "Cancel")).clicked();
                    });
                }
                Dialog::Running { ops, n, lines, step, stop } => {
                    ui.heading(fr_en("Application en cours", "Working"));
                    ui.weak(if *n == 0 { fr_en("Vérification du téléphone avant d'agir… Laisser le câble branché.", "Checking the phone before acting… Leave the cable plugged in.") } else { fr_en("Laisser le câble branché.", "Leave the cable plugged in.") });
                    let finished = lines.iter().filter(|l| l.1.is_some()).count();
                    ui.add(egui::ProgressBar::new(finished as f32 / ops.len().max(1) as f32).text(tr!("{n} sur {}", "{n} of {}", ops.len())));
                    result_list(ui, true, lines);
                    ui.weak(if step.is_empty() { " " } else { step.as_str() });
                    let asked = stop.load(Ordering::Relaxed);
                    if ui.add_enabled(!asked, egui::Button::new(fr_en("Arrêter", "Stop"))).on_hover_text(fr_en("après l'appli en cours", "after the current app")).clicked() {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                Dialog::Sending { step, stop } => {
                    ui.heading(fr_en("Copie vers le téléphone", "Copying to the phone"));
                    ui.weak(fr_en("Laisser le câble branché.", "Leave the cable plugged in."));
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.add(egui::Label::new(step.as_str()).wrap());
                    });
                    ui.add_space(6.0);
                    if ui.add_enabled(!stop.load(Ordering::Relaxed), egui::Button::new(fr_en("Arrêter", "Stop"))).clicked() {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                Dialog::Sent(l) => {
                    let ok = l.iter().any(|(_, r)| r.is_ok());
                    ui.heading(if ok { fr_en("Copié sur le téléphone", "Copied to the phone") } else { fr_en("Copie impossible", "Copy failed") });
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for (p, r) in l.iter() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(p).strong());
                            match r {
                                Ok(s) => drop(ui.add(egui::Label::new(s.todo()).wrap())),
                                Err(e) => warn(ui, RED, e),
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ok {
                            reread = ui.button(fr_en("C'est installé, relire", "Installed, read again")).on_hover_text(fr_en("relit le téléphone pour vérifier", "reads the phone again to check")).clicked();
                        }
                        close = ui.button(fr_en("Fermer", "Close")).clicked() || reread;
                    });
                }
                Dialog::Finished { since } => {
                    let Some((o, lines)) = &self.last else {
                        close = true;
                        return;
                    };
                    ui.heading(if o.stopped.is_some() { fr_en("Arrêté avant la fin", "Stopped before the end") } else { fr_en("Terminé", "Finished") });
                    if let Some(s) = &o.stopped {
                        warn(ui, RED, s);
                    }
                    ui.label(RichText::new(format!("{}.", action::count_text(o))).strong());
                    // les échecs d'abord, puis tout le reste
                    let (bad, good): (Lines, Lines) = lines.iter().cloned().partition(|(_, r)| !matches!(r, Some(Ok(()))));
                    result_list(ui, false, &[bad, good].concat());
                    if o.done.iter().any(|x| x.forced) {
                        warn(ui, ORANGE, fr_en("Appli dangereuse enlevée. Avant de redémarrer, vérifie que le téléphone répond bien ; sinon, reviens en arrière tout de suite.", "Dangerous app removed. Before rebooting, check that the phone still responds well; if not, undo right away."));
                    } else if o.done.iter().any(|x| matches!(x.kind, Kind::Disable | Kind::Uninstall)) {
                        ui.label(fr_en("Pas besoin de redémarrer tout de suite. Fais-le avant le lot suivant, pour vérifier que tout repart bien.", "No need to reboot right away. Do it before the next batch, to check that everything still starts."));
                    }
                    if !by_hand.is_empty() {
                        ui.label(fr_en("La copie de l'APK est toujours sur l'ordinateur. Elle peut être déposée sur le téléphone, pour l'installer à la main.", "The copy of the APK is still on the computer. It can be put on the phone, to be installed by hand."));
                    }
                    if !apps.is_empty() {
                        ui.label(fr_en("Ce téléphone refuse l'installation par câble. Les APK peuvent être déposés dans ses téléchargements, pour les installer à la main.", "This phone refuses installation by cable. The APKs can be put in its downloads, to be installed by hand."));
                    }
                    ui.weak(tr!("Journal : {}", "Journal: {}", o.journal.display()));
                    ui.add_space(6.0);
                    // à droite : loin de l'endroit où l'on vient de cliquer « Appliquer »
                    let ready = since.elapsed() > Duration::from_secs(1);
                    if !ready {
                        ui.ctx().request_repaint_after(Duration::from_millis(200));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        close = ui.add_enabled(ready, egui::Button::new(fr_en("Fermer", "Close"))).clicked();
                        if !apps.is_empty() && ui.add_enabled(ready && !busy, egui::Button::new(fr_en("Copier sur le téléphone", "Copy to the phone"))).on_hover_text(send_hint()).clicked() {
                            send_apps = true;
                        }
                        if !by_hand.is_empty() && ui.add_enabled(ready && !busy, egui::Button::new(send_label())).on_hover_text(send_hint()).clicked() {
                            send = Some(by_hand.clone());
                        }
                        if !o.uncopied.is_empty() && ui.add_enabled(ready, egui::Button::new(fr_en("Retirer sans copie…", "Remove without a copy…"))).on_hover_text(fr_en("montre d'abord un aperçu ; l'outil ne pourra pas les remettre", "shows a preview first; this tool will not be able to restore them")).clicked() {
                            bare = Some(o.uncopied.iter().map(|o| Op { bare: true, ..o.clone() }).collect());
                        }
                    });
                }
            }
        });
        if let Some(ops) = next {
            self.apply(ops);
        } else if send_apps {
            self.send_apps(apps);
        } else if let Some(l) = send {
            self.send(l);
        } else if let Some(ops) = bare {
            self.dialog = Some(Dialog::Confirm { ops, first: false, saved: false, wipe: false });
        } else if let Some(o) = unlock {
            // une appli dangereuse part seule : les autres restent dans la liste, décochées
            self.plan.values_mut().for_each(|a| a.on = false);
            self.plan.insert(o.pkg, Planned { kind: o.kind, on: true, forced: true });
        } else if !close {
            self.dialog = Some(dlg);
        }
        if reread && let Some(s) = self.done.as_ref().and_then(|d| d.phone.as_ref()).map(|p| p.serial.clone()) {
            self.open(&s);
        }
    }

    /// ↑ ↓ : appli précédente ou suivante (sauf pendant la saisie du filtre).
    fn keys(&mut self, ctx: &egui::Context, d: &Done, rows: &[Row]) {
        if self.typing || self.dialog.is_some() || self.show_apks {
            return;
        }
        let step = ctx.input(|i| i.key_pressed(egui::Key::ArrowDown) as i32 - i.key_pressed(egui::Key::ArrowUp) as i32);
        if step == 0 {
            return;
        }
        // sinon egui promène aussi son propre focus de bouton en bouton
        if let Some(id) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        let l: Vec<&String> = rows.iter().filter_map(|r| if let Row::Line(k) = r { Some(&d.report.items[*k].pkg) } else { None }).collect();
        if l.is_empty() {
            return;
        }
        let next = match self.sel.as_ref().and_then(|s| l.iter().position(|x| *x == s)) {
            Some(p) => (p as i32 + step).clamp(0, l.len() as i32 - 1) as usize,
            None => 0,
        };
        self.sel = Some(l[next].clone());
        self.scroll_to_sel = true;
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll(ui.ctx());
        egui::Panel::top("haut").show(ui, |ui| self.top(ui));
        // sorti de `self` le temps de l'affichage : pas de copie du rapport à chaque image
        if let Some(d) = self.done.take() {
            egui::Panel::bottom("bas").show(ui, |ui| self.bottom(ui, &d));
            let rows = self.rows(&d.report);
            self.keys(ui.ctx(), &d, &rows);
            let list_bg = if ui.visuals().dark_mode { ui.visuals().extreme_bg_color } else { Color32::WHITE };
            egui::Panel::left("liste").frame(egui::Frame::new().fill(list_bg).inner_margin(8.0)).resizable(true).default_size(580.0).show(ui, |ui| self.list(ui, &d, &rows));
            // part de hauteur réglable à la souris, gardée quand la fenêtre change et au lancement suivant
            let h = ui.available_height();
            let got = egui::Panel::bottom(egui::Id::unique(("actions", h as i32))).resizable(true).default_size(h * self.split).min_size(150.0).show(ui, |ui| self.actions(ui, &d)).response.rect.height();
            self.follow_split(ui, got / h);
            egui::CentralPanel::default().show(ui, |ui| self.detail(ui, &d));
            self.done = Some(d);
        } else {
            egui::CentralPanel::default().show(ui, |ui| self.welcome(ui));
        }
        if let Some((p, k)) = self.ask_keep.take() {
            self.keep(&p, k);
        }
        if let (Some(p), Some(d)) = (self.ask_send.take(), &self.done) {
            self.send(apk::saved(&d.folder).into_iter().filter(|s| s.pkg == p).collect());
        }
        let ctx = ui.ctx().clone();
        self.settings(&ctx);
        self.apks_window(&ctx);
        self.dialogs(&ctx);
    }
}

fn row_button(ui: &mut egui::Ui, sel: bool, job: egui::text::LayoutJob) -> egui::Response {
    let fill = if sel { Color32::from_rgb(0, 122, 255) } else { Color32::TRANSPARENT };
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.bg_stroke = egui::Stroke::NONE;
        widgets.hovered.bg_stroke = egui::Stroke::NONE;
        widgets.active.bg_stroke = egui::Stroke::NONE;
        ui.add(egui::Button::selectable(sel, job).fill(fill).stroke(egui::Stroke::NONE).corner_radius(0).truncate())
    }).inner
}

fn matches_filter(i: &Item, f: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(f);
    f.is_empty() || has(&i.pkg) || has(&i.advice.why) || i.advice.uad.as_ref().is_some_and(|(_, t)| has(t)) || i.roles.iter().any(|r| has(r))
}


/// Ce que l'on peut faire d'une appli, dans l'ordre à proposer.
fn kinds(r: &Report, i: &Item) -> Vec<Kind> {
    match i.state {
        State::Active if r.best(i) == Kind::Uninstall => vec![Kind::Uninstall],
        State::Active => vec![Kind::Disable, Kind::Uninstall],
        State::Disabled => vec![Kind::Restore, Kind::Uninstall],
        State::Removed => vec![Kind::Restore],
    }
}

fn allowed(i: &Item, k: Kind) -> Result<(), String> {
    match k {
        Kind::Disable => i.can_disable(),
        Kind::Uninstall => i.can_uninstall(),
        Kind::Restore => i.can_restore(),
        Kind::Install => Err(fr_en("ne s'installe pas d'ici", "cannot be installed from here").into()),
    }
}

fn warn(ui: &mut egui::Ui, c: Color32, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(c)).wrap());
}

fn kind_color(k: Kind) -> Color32 {
    match k {
        Kind::Disable => ORANGE,
        Kind::Uninstall => BLUE,
        Kind::Restore | Kind::Install => GREEN,
    }
}

fn uad_word(r: &str) -> &str {
    match r {
        "Recommended" => fr_en("retirable (Recommended)", "removable (Recommended)"),
        "Advanced" => fr_en("averti (Advanced)", "warned (Advanced)"),
        "Expert" => fr_en("expert (Expert)", "expert (Expert)"),
        "Unsafe" => fr_en("dangereux (Unsafe)", "unsafe (Unsafe)"),
        r => r,
    }
}

fn result_list(ui: &mut egui::Ui, follow: bool, lines: &Lines) {
    op_list(ui, follow, lines.iter().map(|(o, r)| match r {
        None => (o, "…".to_string(), Color32::GRAY),
        Some(Ok(())) => (o, fr_en("fait", "done").into(), GREEN),
        Some(Err(e)) => (o, tr!("échec : {e}", "failed: {e}"), RED),
    }));
}

/// `follow` : garder la dernière ligne visible pendant l'application.
fn op_list<'a>(ui: &mut egui::Ui, follow: bool, l: impl Iterator<Item = (&'a Op, String, Color32)>) {
    egui::ScrollArea::vertical().id_salt(("ops", follow)).max_height(300.0).stick_to_bottom(follow).auto_shrink([false, true]).show(ui, |ui| {
        for (o, note, c) in l {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(kind_color(o.kind), o.kind.label());
                ui.label(&o.pkg);
                if !note.is_empty() {
                    ui.colored_label(c, note);
                }
            });
        }
    });
}

/// Tableau « champ : valeur ». `id` change avec l'appli : egui garderait sinon les
/// hauteurs de la précédente.
fn grid(ui: &mut egui::Ui, id: &str, fields: &[(&str, String)]) {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 4.0]).min_col_width(100.0).show(ui, |ui| {
        for (k, v) in fields {
            ui.weak(*k);
            ui.add(egui::Label::new(v).selectable(true));
            ui.end_row();
        }
    });
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn open_folder(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| tr!("dossier {} : {e}", "folder {}: {e}", dir.display()))?;
    let prog = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let mut c = std::process::Command::new(prog).arg(dir).spawn().map_err(|e| tr!("ouverture impossible ({e}) : {}", "cannot open ({e}): {}", dir.display()))?;
    std::thread::spawn(move || c.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_text_does_not_move_on_hover() {
        let ctx = egui::Context::default();
        let render = |pos: egui::Pos2| {
            let input = egui::RawInput { events: vec![egui::Event::PointerMoved(pos)], ..Default::default() };
            ctx.run_ui(input, |ui| {
                let mut job = egui::text::LayoutJob::default();
                job.append("Google Drive", 0.0, egui::TextFormat::default());
                row_button(ui, false, job);
            })
        };
        let text_pos = |mut output: egui::FullOutput| {
            output.textures_delta.clear();
            output.shapes.into_iter().find_map(|s| match s.shape {
                egui::Shape::Text(text) => Some(text.pos),
                _ => None,
            }).unwrap()
        };
        let unhovered = text_pos(render(egui::pos2(300.0, 300.0)));
        let hovered = text_pos(render(egui::pos2(20.0, 20.0)));
        assert_eq!(unhovered, hovered);
    }
}
