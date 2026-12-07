//! Links against the Python given by `PYO3_PYTHON` and records its prefix, so the embedded
//! interpreter finds its stdlib without any environment (D-59: isolated config).
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");
    let py = std::env::var("PYO3_PYTHON").expect("set PYO3_PYTHON to a Python 3.14 (see build.sh)");
    let out = Command::new(&py)
        .args(["-c", "import sys, sysconfig; print(sys.base_prefix); print(sysconfig.get_config_var('LIBDIR'))"])
        .output()
        .expect("run PYO3_PYTHON");
    let s = String::from_utf8(out.stdout).unwrap();
    let mut l = s.lines();
    let home = l.next().unwrap();
    let libdir = l.next().unwrap();
    println!("cargo:rustc-env=XIN_PY_HOME={home}");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{libdir}");
}
