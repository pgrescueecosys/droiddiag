//! Règles de sûreté et formats, sans téléphone.
use droiddiag::report::{View, analyse};
use droiddiag::rules::{Choices, Rules, Verdict};
use droiddiag::snapshot::{Snapshot, decode};

#[test]
fn paquets_a_risque_intouchables() {
    let r = Rules::builtin();
    assert!(r.len() > 5000);
    for p in [
        "com.miui.securitycenter", "com.miui.securitycore", "com.miui.securityadd", "com.xiaomi.finddevice", "com.miui.powerkeeper",
        "com.miui.packageinstaller", "com.miui.global.packageinstaller", "com.miui.home", "com.android.systemui", "com.mediatek",
        "com.google.android.ext.shared", "com.android.htmlviewer",
    ] {
        assert_eq!(r.advice(p).verdict, Verdict::Never, "{p}");
    }
    assert_eq!(r.advice("com.google.android.apps.walletnfcrel").verdict, Verdict::Protected);
}

#[test]
fn une_liste_plus_recente_peut_retirer_une_proposition() {
    let v = |removal: &str| {
        let j = format!(r#"{{"com.miui.msa.global":{{"description":"x","removal":"{removal}"}}}}"#);
        Rules::with_list(&j, "20270101").unwrap().advice("com.miui.msa.global").verdict
    };
    assert_eq!(v("Recommended"), Verdict::First);
    assert_eq!(v("Expert"), Verdict::Leave);
    assert_eq!(v("Unsafe"), Verdict::Never);
}

#[test]
fn choix() {
    assert!(Choices::parse("*").is_err());
    assert!(Choices::parse("a b").is_err());
    assert!(Choices::parse("com.x; reboot").is_err());
    let c = Choices::parse("com.a.*\n!com.a.b # sauf\n").unwrap();
    assert!(c.keeps("com.a.c") && !c.keeps("com.a.b") && !c.keeps("com.b"));
    assert_eq!(Choices::parse(&c.to_text()).unwrap(), c);
}

const OLD: &str = "ro.product.device = ruby\r\n\r\n== SYSTEME ==\r\npackage:com.miui.home\r\npackage:com.miui.msa.global\r\n\r\n== DESACTIVEES ==\r\n\r\n== INSTALLEES ==\r\npackage:a.b  installer=null\r\n";

#[test]
fn releves() {
    let s = Snapshot::parse(OLD).unwrap();
    assert_eq!((s.system.len(), s.user.len(), s.gaps.len()), (2, 1, 1));
    let u16le: Vec<u8> = [0xFF, 0xFE].into_iter().chain(OLD.encode_utf16().flat_map(u16::to_le_bytes)).collect();
    assert_eq!(Snapshot::parse(&decode(&u16le).unwrap()).unwrap(), s);
    let bom = [&[0xEF, 0xBB, 0xBF], OLD.as_bytes()].concat();
    assert_eq!(Snapshot::parse(&decode(&bom).unwrap()).unwrap(), s);
    assert_eq!(Snapshot::parse(&s.to_text()).unwrap(), s);
    assert!(Snapshot::parse("").is_err());
}

#[test]
fn chaque_appli_figure_au_rapport_complet() {
    let s = Snapshot::parse(OLD).unwrap();
    let r = analyse(s, &Rules::builtin(), &Choices::default());
    let t = r.to_text(View::All);
    for i in &r.items {
        assert_eq!(t.lines().filter(|l| l.split_whitespace().next() == Some(&i.pkg)).count(), 1, "{}", i.pkg);
    }
}

#[test]
fn mise_a_jour_de_la_liste() {
    use droiddiag::uad;
    use std::io::{Read, Write};
    let dir = std::env::temp_dir().join(format!("droiddiag-uad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // petit serveur local : une réponse par contenu
    let serve = |body: String, date: &'static str| {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 4096]);
            let _ = write!(c, "HTTP/1.1 200 OK\r\nDate: {date}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        url
    };
    let full = include_str!("../data/uad_lists.json");
    let day = "Mon, 04 Jan 2027 08:00:00 GMT";
    // tronquée, trop courte, ou sans les paquets dangereux : refusée, rien n'est gardé
    let bad = [full[..full.len() / 2].to_string(), r#"{"a.b":{"description":"","removal":"Recommended"}}"#.into(), full.replace("\"Unsafe\"", "\"Recommended\"")];
    for b in bad {
        assert!(uad::update(&serve(b, day), &dir).is_err());
    }
    assert_eq!(uad::load(&dir).0.date, uad::BUILTIN);
    let r = uad::update(&serve(full.into(), day), &dir).unwrap();
    assert_eq!(uad::show_date(&r.date), "04/01/2027");
    assert_eq!(uad::load(&dir).0.date, "20270104");
    // abîmée après coup : retour à la liste intégrée, et c'est dit
    std::fs::write(dir.join("uad-20270104.json"), "{").unwrap();
    let (r, warn) = uad::load(&dir);
    assert!(r.date == uad::BUILTIN && warn.is_some());
    // plus vieille que celle du programme : ignorée
    std::fs::rename(dir.join("uad-20270104.json"), dir.join("uad-20260101.json")).unwrap();
    assert!(uad::load(&dir).1.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
