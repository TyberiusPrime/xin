//! Links against the Python 3.14 named by `PYO3_PYTHON` and embeds the `xin` package (D-74):
//! - the interpreter's prefix is baked in (`XIN_PY_HOME`), so the embedded interpreter finds its
//!   stdlib without any environment (D-59: isolated configuration), and an rpath to libpython;
//! - every module of `py/xin/` is compiled by that interpreter (marshalled code objects) and
//!   embedded with its source, which tracebacks and the stubs read;
//! - `XIN_PY_LIBRARY_HASH`: a hash of the interpreter's version and the sources, which marks
//!   the stubs (`.xin/py/xin/__init__.pyi`) so that they are rewritten when it changes.
//!
//! Build scripts can't use fs-err's error context without a dependency, so plain std here.
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

const COMPILE: &str = r#"
import hashlib, marshal, os, sys
src, out = sys.argv[1], sys.argv[2]
h = hashlib.sha256(sys.version.encode())
for name in sorted(os.listdir(src)):
    if not name.endswith(".py"):
        continue
    with open(os.path.join(src, name), "rb") as f:
        data = f.read()
    h.update(name.encode() + b"\0" + data + b"\0")
    code = compile(data, "<xin>/xin/" + name, "exec", dont_inherit=True)
    with open(os.path.join(out, name + ".marshal"), "wb") as f:
        f.write(marshal.dumps(code))
    print("module", name)
print("hash", h.hexdigest())
print("home", sys.base_prefix)
import sysconfig
print("libdir", sysconfig.get_config_var("LIBDIR"))
print("version", sys.version_info[0], sys.version_info[1])
"#;

fn main() {
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");
    println!("cargo:rerun-if-changed=py/xin");
    let Ok(py) = std::env::var("PYO3_PYTHON") else {
        panic!("xin-py: set PYO3_PYTHON to a Python 3.14 (the dev shell does: `nix develop`)");
    };
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let src = manifest.join("py/xin");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("xin");
    std::fs::create_dir_all(&out).unwrap_or_else(|e| panic!("create {}: {e}", out.display()));
    let res = Command::new(&py)
        .args(["-I", "-c", COMPILE])
        .arg(&src)
        .arg(&out)
        .output()
        .unwrap_or_else(|e| panic!("xin-py: can't run PYO3_PYTHON={py}: {e}"));
    if !res.status.success() {
        panic!(
            "xin-py: compiling py/xin with {py} failed:\n{}",
            String::from_utf8_lossy(&res.stderr)
        );
    }
    let text = String::from_utf8(res.stdout).unwrap();
    let mut modules = Vec::new();
    let (mut hash, mut home, mut libdir, mut version) = (None, None, None, None);
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap();
        match key {
            "module" => modules.push(value.to_owned()),
            "hash" => hash = Some(value.to_owned()),
            "home" => home = Some(value.to_owned()),
            "libdir" => libdir = Some(value.to_owned()),
            "version" => version = Some(value.to_owned()),
            _ => unreachable!(),
        }
    }
    if version.as_deref() != Some("3 14") {
        panic!(
            "xin-py: PYO3_PYTHON={py} is Python {version:?}, the graph program needs 3.14 (t-strings)"
        );
    }
    println!("cargo:rustc-env=XIN_PY_HOME={}", home.unwrap());
    println!("cargo:rustc-env=XIN_PY_LIBRARY_HASH={}", hash.unwrap());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", libdir.unwrap());
    let mut table =
        String::from("/// The `xin` package: (module, is a package, file name, source, code).\n");
    table.push_str("pub static MODULES: &[(&str, bool, &str, &str, &[u8])] = &[\n");
    for m in &modules {
        let stem = m.strip_suffix(".py").unwrap();
        let (name, pkg) = if stem == "__init__" {
            ("xin".to_owned(), true)
        } else {
            (format!("xin.{stem}"), false)
        };
        writeln!(
            table,
            "    ({name:?}, {pkg}, \"<xin>/xin/{m}\", include_str!({:?}), include_bytes!({:?})),",
            src.join(m),
            out.join(format!("{m}.marshal"))
        )
        .unwrap();
    }
    table.push_str("];\n");
    std::fs::write(out.join("modules.rs"), table).unwrap();
}
