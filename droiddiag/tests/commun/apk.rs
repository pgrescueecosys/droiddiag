//! Fabrique de petits APK, lisibles par `pack` et par le faux téléphone. Pas de vraie signature :
//! le bloc v2 est bien formé, avec un certificat inventé.
use std::path::Path;

pub struct Fab<'a> {
    pub pkg: &'a str,
    pub split: &'a str,
    pub code: u32,
    pub cert: &'a str,
    pub abi: &'a str,
    pub sdk: (u32, u32),
}

impl Default for Fab<'_> {
    fn default() -> Self {
        Fab { pkg: "org.essai", split: "", code: 1, cert: "certificat A", abi: "", sdk: (21, 34) }
    }
}

fn p16(v: &mut Vec<u8>, n: usize) {
    v.extend((n as u16).to_le_bytes());
}
fn p32(v: &mut Vec<u8>, n: usize) {
    v.extend((n as u32).to_le_bytes());
}
fn framed(b: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    p32(&mut v, b.len());
    v.extend(b);
    v
}

/// Même calcul que Java : ce que `dumpsys` affiche pour ce certificat.
pub fn hash(cert: &str) -> String {
    format!("{:x}", cert.bytes().fold(1i32, |h, b| h.wrapping_mul(31).wrapping_add(b as i8 as i32)))
}

impl Fab<'_> {
    fn manifest(&self) -> Vec<u8> {
        // les 4 premiers textes sont des noms d'attributs, repérés par leur numéro
        let version = format!("{}.0", self.code);
        let words = ["versionCode", "versionName", "minSdkVersion", "targetSdkVersion", "package", "split", "manifest", "uses-sdk", self.pkg, self.split, &version];
        let (mut data, mut at) = (Vec::new(), Vec::new());
        for w in words {
            p32(&mut at, data.len());
            p16(&mut data, w.len());
            w.encode_utf16().for_each(|c| p16(&mut data, c as usize));
            p16(&mut data, 0);
        }
        let mut pool = Vec::new();
        p16(&mut pool, 1);
        p16(&mut pool, 28);
        for n in [28 + at.len() + data.len(), words.len(), 0, 0, 28 + at.len(), 0] {
            p32(&mut pool, n);
        }
        pool.extend(at);
        pool.extend(data);
        let mut map = Vec::new();
        p16(&mut map, 0x180);
        p16(&mut map, 8);
        p32(&mut map, 24);
        [0x0101021b, 0x0101021c, 0x0101020c, 0x01010270].iter().for_each(|n| p32(&mut map, *n));
        let tag = |name: usize, attrs: &[(usize, u8, usize)]| {
            let mut v = Vec::new();
            p16(&mut v, 0x102);
            p16(&mut v, 16);
            p32(&mut v, 36 + 20 * attrs.len());
            [1, 0xffff_ffff, 0xffff_ffff, name].iter().for_each(|n| p32(&mut v, *n));
            [20, 20, attrs.len(), 0, 0, 0].iter().for_each(|n| p16(&mut v, *n));
            for (key, kind, val) in attrs {
                p32(&mut v, 0xffff_ffff);
                p32(&mut v, *key);
                p32(&mut v, if *kind == 3 { *val } else { 0xffff_ffff });
                v.extend([8, 0, 0, *kind]);
                p32(&mut v, *val);
            }
            v
        };
        let mut l = vec![(0, 0x10, self.code as usize), (1, 3, 10), (4, 3, 8)];
        if !self.split.is_empty() {
            l.push((5, 3, 9));
        }
        let body = [pool, map, tag(6, &l), tag(7, &[(2, 0x10, self.sdk.0 as usize), (3, 0x10, self.sdk.1 as usize)])].concat();
        let mut v = Vec::new();
        p16(&mut v, 3);
        p16(&mut v, 8);
        p32(&mut v, 8 + body.len());
        v.extend(body);
        v
    }

    pub fn write(&self, to: &Path) {
        let mut files = vec![("AndroidManifest.xml".to_string(), self.manifest())];
        // lu par le faux téléphone
        files.push(("essai.txt".into(), format!("PKG={} CODE={} SIG={} \n", self.pkg, self.code, hash(self.cert)).into_bytes()));
        if !self.abi.is_empty() {
            files.push((format!("lib/{}/libx.so", self.abi), vec![0]));
        }
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (n, b) in &files {
            let at = out.len();
            for (v, central) in [(&mut out, false), (&mut dir, true)] {
                p32(v, if central { 0x0201_4b50 } else { 0x0403_4b50 });
                if central {
                    p16(v, 20);
                }
                [20, 0, 0, 0, 0].iter().for_each(|x| p16(v, *x));
                [0, b.len(), b.len()].iter().for_each(|x| p32(v, *x));
                [n.len(), 0].iter().for_each(|x| p16(v, *x));
                if central {
                    [0, 0, 0].iter().for_each(|x| p16(v, *x));
                    p32(v, 0);
                    p32(v, at);
                }
                v.extend(n.as_bytes());
            }
            out.extend(b);
        }
        if !self.cert.is_empty() {
            let data = [framed(&[]), framed(&framed(self.cert.as_bytes())), framed(&[])].concat();
            let signer = [framed(&data), framed(&[]), framed(&[])].concat();
            let v2 = framed(&framed(&signer));
            let mut pairs = ((v2.len() + 4) as u64).to_le_bytes().to_vec();
            p32(&mut pairs, 0x7109_871a);
            pairs.extend(v2);
            let size = ((pairs.len() + 24) as u64).to_le_bytes();
            out.extend(size);
            out.extend(pairs);
            out.extend(size);
            out.extend(b"APK Sig Block 42");
        }
        let at = out.len();
        out.extend(&dir);
        p32(&mut out, 0x0605_4b50);
        [0, 0, files.len(), files.len()].iter().for_each(|x| p16(&mut out, *x));
        p32(&mut out, dir.len());
        p32(&mut out, at);
        p16(&mut out, 0);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::write(to, out).unwrap();
    }
}
