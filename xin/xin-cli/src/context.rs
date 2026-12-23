//! What the commands start from: the store (`--store`, or `.xin/store` here), the project it is
//! the store of, that project's graph and other stores (D-42), and its lock file (D-23).

use std::path::{Path, PathBuf};

use fs_err as fs;
use xin_store::{InitOptions, Pass, Store};

use crate::error::{Context, Wrap};
use crate::{Res, err};

/// The project's lock file, in its root.
pub(crate) const LOCK: &str = "xin.lock";

/// The store a command works on.
pub(crate) struct Ctx {
    /// `--store`, as given.
    pub given: Option<PathBuf>,
    /// `--store`, or `.xin/store` in the current directory.
    pub store_path: PathBuf,
}

impl Ctx {
    pub fn new(given: Option<PathBuf>) -> Self {
        let store_path = given.clone().unwrap_or_else(|| PathBuf::from(".xin/store"));
        Ctx { given, store_path }
    }

    /// Open the store.
    pub fn open(&self) -> Res<Store> {
        self.check_link()?;
        Store::open(&self.store_path, None).pass()
    }

    /// Open the store only to read it, leaving no trace in it (D-189): for commands that only
    /// show something. Writing through it fails.
    pub fn open_to_read(&self) -> Res<Store> {
        self.check_link()?;
        Store::open_unleased(&self.store_path, None).pass()
    }

    /// An error if the store path is a link that leads to no store.
    fn check_link(&self) -> Res<()> {
        if !self.store_path.join(xin_store::store::HEADER).exists()
            && let Some(e) = broken_link(&self.store_path)
        {
            return Err(e);
        }
        Ok(())
    }

    /// A command's own store argument (`xin store init|upgrade|rm [PATH]`), else the store.
    pub fn path_or(&self, path: Option<PathBuf>) -> PathBuf {
        path.unwrap_or_else(|| self.store_path.clone())
    }

    /// The project root, if the store is a project's (`<root>/.xin/store`).
    pub fn root(&self) -> Option<PathBuf> {
        project_of(&self.store_path)
    }

    /// The project's lock file, if the store is a project's.
    pub fn lock(&self) -> Option<PathBuf> {
        self.root().map(|root| root.join(LOCK))
    }

    /// The project of the store, with its graph (`xin.json`), which declares its other stores.
    pub fn project(&self) -> Res<Project> {
        let root = self.root().with_context(|| {
            format!(
                "{}: not a project store (<project>/.xin/store)",
                self.store_path.display()
            )
        })?;
        let file = root.join("xin.json");
        if !file.exists() {
            return Err(err!(
                "{}: no graph yet; `xin build` (or `xin eval`) writes it from the graph program",
                file.display()
            ));
        }
        let text = fs::read_to_string(&file).pass()?;
        let graph = xin_graph::parse(&text).wrap(|e| format!("{}: {e}", file.display()))?;
        Ok(Project { root, graph })
    }

    /// The store of the project in `root` (`xin build`, `xin watch`): `--store`, else its
    /// `.xin/store`, created if there is none.
    pub fn project_store(&self, root: &Path) -> Res<Store> {
        if let Some(p) = &self.given {
            return Store::open(p, None).pass();
        }
        let p = root.join(".xin/store");
        if p.join(xin_store::store::HEADER).exists() {
            Store::open(&p, None).pass()
        } else if let Some(e) = broken_link(&p) {
            Err(e)
        } else {
            eprintln!("xin: creating the project store {}", p.display());
            fs::create_dir_all(&p).pass()?;
            xin_py::ignore_xin_dir(root).pass()?;
            Store::init(&p, InitOptions::default()).pass()
        }
    }
}

/// The error for a store path that is a link to no store: the project store moved to
/// another disk and on again, or a clone (D-68) moved away from its project. `None` if `p`
/// is no link.
fn broken_link(p: &Path) -> Option<xin_store::Report<crate::error::CliError>> {
    let to = fs::read_link(p).ok()?;
    // A relative target is relative to the link's directory.
    let at = p.parent().unwrap_or(Path::new("")).join(&to);
    let at = xin_store::lexical(&std::path::absolute(&at).unwrap_or(at));
    let what = if fs::symlink_metadata(&at).is_ok() {
        "what is there is not a xin store"
    } else {
        "nothing is there"
    };
    Some(err!(
        "{} is a link to {}, but {what} (the store moved, or its disk is not mounted?). \
         If the store moved, point the link at its new place (`ln -sfn <new place> {}`), \
         then run `xin store attach`",
        p.display(),
        at.display(),
        p.display(),
    ))
}

/// A project: its root and its graph as last written (`xin.json`).
pub(crate) struct Project {
    pub root: PathBuf,
    pub graph: xin_graph::Graph,
}

impl Project {
    /// The project's lock file.
    pub fn lock(&self) -> PathBuf {
        self.root.join(LOCK)
    }

    /// The stores the graph declares (D-42), with `project` the project's own store.
    pub fn open_stores(&self, project: &Store) -> Res<Vec<(String, Store)>> {
        self.graph.open_stores(&self.root, project).pass()
    }

    /// [`Self::open_stores`], only to read them (D-189).
    pub fn open_stores_to_read(&self, project: &Store) -> Res<Vec<(String, Store)>> {
        self.graph.open_stores_unleased(&self.root, project).pass()
    }

    /// [`refresh_roots`] for this project.
    pub fn refresh_roots(
        &self,
        project: &Store,
        attached: &[(String, Store)],
    ) -> Vec<(String, usize)> {
        refresh_roots(project, attached, &self.root, &self.graph)
    }
}

/// The project root of a store at `<root>/.xin/store`. In a clone, `.xin/store` is a symlink
/// to the project's store: its root is the clone, not where the link leads (D-68).
pub(crate) fn project_of(store: &Path) -> Option<PathBuf> {
    xin_graph::results::project_root(store)
}

/// Rewrite this project's root in each of its stores (D-42): its stubs there, plus the
/// outputs of jobs the graph places there (D-43). Failures are reported, not fatal: the
/// next build or gc tries again. Returns (store, objects rooted) for the stores done.
pub(crate) fn refresh_roots(
    project: &Store,
    attached: &[(String, Store)],
    root: &Path,
    graph: &xin_graph::Graph,
) -> Vec<(String, usize)> {
    let mut done = Vec::new();
    for (name, s) in attached.iter().filter(|(_, s)| s.writable()) {
        let r = xin_graph::locations::wanted_in(project, graph, name)
            .map_err(|e| e.to_string())
            .and_then(|wanted| {
                project
                    .refresh_root_in(s, root, &wanted)
                    .map_err(|e| e.to_string())
            });
        match r {
            Ok(n) => done.push((name.clone(), n)),
            Err(e) => eprintln!("xin: could not register this project's root in store {name}: {e}"),
        }
    }
    done
}
