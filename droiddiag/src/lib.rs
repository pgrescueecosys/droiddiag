//! `droiddiag` — diagnostic et débloat réversible d'un téléphone Android par `adb`.
//!
//! Aucune interface ici : la commande et la fenêtre s'appuient sur les mêmes règles.
//! - `adb`      : dialogue avec le téléphone
//! - `apk`      : copie des APK avant un retrait, et réinstallation
//! - `pack`     : lecture des fichiers APK sur l'ordinateur
//! - `install`  : installation d'APK par lot, avec journal
//! - `lang`     : français ou anglais
//! - `snapshot` : état du téléphone (applis, rôles), enregistrable en texte
//! - `rules`    : avis UAD-NG, avis en français, paquets intouchables
//! - `report`   : lignes classées et rapport texte
//! - `action`   : désactive, retire, remet, avec journal
//! - `uad`      : mise à jour de la liste UAD-NG, sur demande
//! - `store`    : un dossier par téléphone (choix, rapports, journaux)
pub mod action;
pub mod adb;
pub mod apk;
pub mod install;
pub mod lang;
pub mod pack;
pub mod report;
pub mod rules;
pub mod snapshot;
pub mod store;
pub mod uad;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Libellés des commandes adb qui durent : appelé avant chaque étape de lecture.
pub type Steps<'a> = &'a mut dyn FnMut(&str);
