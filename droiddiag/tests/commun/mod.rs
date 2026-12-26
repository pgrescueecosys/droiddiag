//! Faux téléphone jetable.
#![allow(dead_code)]
pub mod apk;
use droiddiag::adb::{Adb, Phone};
use droiddiag::report::{Report, analyse};
use droiddiag::rules::{Choices, Rules};
use droiddiag::store::{Folder, Store};
use std::fs;
use std::path::PathBuf;

pub struct Fake {
    pub dir: PathBuf,
}

impl Fake {
    pub fn new(name: &str) -> Fake {
        let dir = std::env::temp_dir().join(format!("droiddiag-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = Fake { dir };
        f.put("devices", "ABCD1234 device usb:1-1 product:ruby model:22101316G device:ruby\n");
        f.put("props", "ro.product.model=22101316G\nro.product.device=ruby\nro.build.version.release=14\nro.boot.flash.locked=1\nro.build.version.sdk=34\nro.product.cpu.abilist=arm64-v8a,armeabi-v7a\n");
        f.put("settings", "default_input_method=com.google.android.inputmethod.latin/.LatinIME\nsms_default_application=com.google.android.apps.messaging\n");
        f.put("system", "com.miui.home\ncom.android.systemui\ncom.miui.analytics\ncom.miui.msa.global\ncom.miui.daemon\ncom.miui.player\ncom.miui.calculator\ncom.google.android.gm\ncom.google.android.apps.messaging\ncom.google.android.devicelockcontroller\ncom.longcheertel.cit\n");
        f.put("user", "net.bnpparibas.mescomptes com.android.vending\ncom.whatsapp com.android.vending\ncom.opera.preinstall android\norg.pyclip3 com.google.android.packageinstaller\n");
        f.put("disabled", "com.google.android.devicelockcontroller\n");
        let adb = f.dir.join("adb");
        fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/faux-adb.sh"), &adb).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&adb, fs::Permissions::from_mode(0o755)).unwrap();
        f
    }

    pub fn put(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }

    pub fn log(&self) -> String {
        fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    pub fn adb(&self) -> Adb {
        Adb::find(Some(self.dir.join("adb")))
    }

    pub fn phone(&self) -> Phone {
        self.adb().pick(None).unwrap()
    }

    pub fn read(&self, choices: &str) -> (Report, Folder) {
        let p = self.phone();
        let s = p.read(&mut |_| {}).unwrap();
        let folder = Store::new(Some(self.dir.join("sortie"))).phone(&s, &p.serial);
        (analyse(s, &Rules::builtin(), &Choices::parse(choices).unwrap()).with_folder(&folder, &Rules::builtin()), folder)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
