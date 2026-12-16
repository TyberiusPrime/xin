//! `xin nix resolve` (D-35): a flake attribute or an expression to Nix store paths.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Subcommand;
use xin_sandbox::NixSpec;
use xin_store::{LockFile, Pass};

use crate::Res;
use crate::context::Ctx;

#[derive(Subcommand)]
pub(crate) enum NixCmd {
    /// Resolve a flake attribute or an expression to Nix store paths.
    ///
    /// Answers from the lock file if possible, otherwise evaluates, builds and pins. Imports the
    /// result into the store (rooted).
    Resolve {
        /// Flake reference, e.g. `github:NixOS/nixpkgs/<rev>` or `path:./tools/x`.
        flake: String,
        /// Attribute of the flake (default: its default package).
        #[arg(long, conflicts_with = "expr")]
        attr: Option<String>,
        /// A function applied to the flake's package set, e.g.
        /// `pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])`.
        #[arg(long)]
        expr: Option<String>,
        /// The lock file.
        #[arg(long, default_value = "xin.lock")]
        lock: PathBuf,
    },
}

/// `xin nix …`.
pub(crate) fn run(cx: &Ctx, cmd: NixCmd) -> Res<ExitCode> {
    let NixCmd::Resolve {
        flake,
        attr,
        expr,
        lock,
    } = cmd;
    let s = cx.open()?;
    let spec = match &expr {
        Some(e) => NixSpec::expr(&flake, e),
        None => NixSpec::attr(&flake, attr.as_deref()),
    };
    let mut l = LockFile::load(&lock).pass()?;
    let r = xin_sandbox::resolve(&s, &mut l, &spec, None).pass()?;
    l.save().pass()?;
    eprintln!("{:?} ({})", r.how, r.locked);
    for p in &r.paths {
        println!("{p}");
    }
    Ok(ExitCode::SUCCESS)
}
