//! Version anglaise. À part : la langue vaut pour tout le programme de test.
use droiddiag::lang;
use droiddiag::report::{GROUPS, View, analyse};
use droiddiag::rules::{Choices, Rules};
use droiddiag::snapshot::Snapshot;
use droiddiag::uad::show_date;

const FR: &str = include_str!("../data/avis_fr.txt");
const EN: &str = include_str!("../data/avis_en.txt");

fn pkgs(t: &str) -> Vec<&str> {
    let mut l: Vec<&str> = t.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| l.split('|').next()).collect();
    l.sort();
    l
}

#[test]
fn rapport_en_anglais() {
    assert_eq!(pkgs(FR), pkgs(EN), "chaque avis existe dans les deux langues");
    lang::set(true);
    let mut t = String::from("ro.product.device = essai\nro.product.model = Test\n\n== SYSTEME ==\n");
    pkgs(FR).iter().for_each(|p| t += &format!("package:{p}\n"));
    t += "package:com.android.settings\npackage:com.inconnue\n\n== DESACTIVEES ==\n\n== INSTALLEES ==\npackage:org.a  installer=null\n\n== RETIREES ==\npackage:org.b\n\n== EN SERVICE ==\nclavier : com.miui.qr\nécran d'accueil : com.miui.compass\n\n== MANQUES ==\n";
    let r = analyse(Snapshot::parse(&t).unwrap(), &Rules::builtin(), &Choices::default());
    let text = r.to_text(View::All);
    let accents = |s: &str| s.contains(['é', 'è', 'ê', 'à', 'ç', 'û', 'î', '«']);
    for l in text.lines().chain(GROUPS.iter().flat_map(|g| [g.title(), g.legend()])).chain(r.items.iter().map(|i| i.advice.why.as_str())) {
        // les étiquettes de l'en-tête sont alignées : « Android      : »
        assert!(!accents(l) && (!l.contains(" : ") || l.find(" : ") == Some(12)) && !l.contains("appli "), "reste du français : {l}");
    }
    assert!(text.contains("com.miui.qr (keyboard)") && r.get("com.miui.compass").unwrap().risk().danger());
    assert_eq!((show_date("20261225").as_str(), r.snap.device().as_str()), ("2026-12-25", "essai"));
    // sans téléphone nommé, le dossier est le même dans les deux langues
    assert_eq!(Snapshot::default().device(), "inconnu");
}
