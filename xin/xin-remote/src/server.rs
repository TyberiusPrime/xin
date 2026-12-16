//! The xin server (D-48): serves one store over HTTP, signing the claims it hands out.
//! Synchronous, a few worker threads, like the rest of xin. Plain HTTP: put TLS and
//! access control in front of it (a reverse proxy) for now.

use std::collections::BTreeMap;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};

use xin_store::{HashKind, Id, Report, Store, StoreError, Value, archive};

use crate::proto::{self, Claim, LookupAnswer, ObjectInfo};
use crate::sign::SecretKey;

/// Request bodies bigger than this are refused.
const MAX_BODY: u64 = 64 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("listening on {addr}: {why}")]
    Listen { addr: String, why: String },
}

pub struct Server {
    http: tiny_http::Server,
    store: Store,
    key: SecretKey,
    stopping: AtomicBool,
    threads: usize,
}

struct Reply {
    status: u16,
    body: Body,
}

enum Body {
    Json(Value),
    /// A content stream (D-49) and its length.
    Stream(Box<dyn Read + Send>, u64),
    /// A content stream, zstd-compressed (D-51): length unknown, sent chunked.
    Zstd(Box<dyn Read + Send>),
}

/// zstd's default level: about as fast as a disk on one core, and it shrinks text a lot.
const ZSTD_LEVEL: i32 = 3;

fn json(body: Value) -> Reply {
    Reply {
        status: 200,
        body: Body::Json(body),
    }
}

fn err(status: u16, why: impl Into<String>) -> Reply {
    Reply {
        status,
        body: Body::Json(Value::object([("error", Value::str(why.into()))])),
    }
}

impl Server {
    /// Listen on `addr` (`host:port`; port 0 picks one), serving `store`.
    pub fn bind(
        addr: &str,
        store: Store,
        key: SecretKey,
        threads: usize,
    ) -> Result<Server, Report<ServerError>> {
        let http = tiny_http::Server::http(addr).map_err(|e| ServerError::Listen {
            addr: addr.to_owned(),
            why: e.to_string(),
        })?;
        Ok(Server {
            http,
            store,
            key,
            stopping: AtomicBool::new(false),
            threads: threads.max(1),
        })
    }

    pub fn addr(&self) -> Option<SocketAddr> {
        self.http.server_addr().to_ip()
    }

    /// Serve until [`Server::stop`].
    pub fn run(&self) {
        std::thread::scope(|s| {
            for _ in 0..self.threads {
                s.spawn(|| {
                    while !self.stopping.load(Ordering::SeqCst) {
                        match self.http.recv() {
                            Ok(rq) => self.respond(rq),
                            Err(_) => break,
                        }
                    }
                });
            }
        });
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        for _ in 0..self.threads {
            self.http.unblock();
        }
    }

    fn respond(&self, mut rq: tiny_http::Request) {
        let reply = self.handle(&mut rq);
        let mut headers = vec![];
        let (kind, data, len): (&str, Box<dyn Read + Send>, Option<u64>) = match reply.body {
            Body::Json(v) => {
                let b = v.pretty();
                let n = b.len() as u64;
                (
                    "application/json",
                    Box::new(std::io::Cursor::new(b)),
                    Some(n),
                )
            }
            Body::Stream(r, n) => ("application/octet-stream", r, Some(n)),
            Body::Zstd(r) => {
                headers.push(
                    tiny_http::Header::from_bytes("Content-Encoding", "zstd")
                        .expect("a valid header"),
                );
                ("application/octet-stream", r, None)
            }
        };
        headers.push(tiny_http::Header::from_bytes("Content-Type", kind).expect("a valid header"));
        let resp = tiny_http::Response::new(
            tiny_http::StatusCode(reply.status),
            headers,
            data,
            len.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
            None,
        );
        // The client may be gone; nothing to do about it.
        let _ = rq.respond(resp);
    }

    fn handle(&self, rq: &mut tiny_http::Request) -> Reply {
        use tiny_http::Method::{Get, Post};
        let url = rq.url().to_owned();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        if let Some(rest) = path.strip_prefix("/v1/m/") {
            return self.manifest(rq.method(), rest);
        }
        if let Some(rest) = path.strip_prefix("/v1/o/") {
            let zstd = rq.headers().iter().any(|h| {
                h.field.equiv("Accept-Encoding")
                    && h.value
                        .as_str()
                        .split(',')
                        .any(|e| e.split(';').next().unwrap_or("").trim() == "zstd")
            });
            return self.content(rq.method(), rest, query, zstd);
        }
        match (rq.method(), path) {
            (Get, "/v1/info") => json(Value::object([
                ("v", Value::Int(1)),
                ("store_id", Value::str(&self.store.header().store_id)),
                (
                    "keys",
                    Value::Array(vec![Value::str(self.key.public().to_string())]),
                ),
                ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ])),
            (Post, "/v1/lookup") => {
                let mut body = Vec::new();
                if let Err(e) = rq.as_reader().take(MAX_BODY + 1).read_to_end(&mut body) {
                    return err(400, format!("reading the request: {e}"));
                }
                if body.len() as u64 > MAX_BODY {
                    return err(413, "request too big");
                }
                let ihs = match Value::decode_lenient(&body)
                    .map_err(|e| e.to_string())
                    .and_then(|v| proto::parse_lookup_request(&v))
                {
                    Ok(ihs) => ihs,
                    Err(e) => return err(400, e),
                };
                match self
                    .lookup(&ihs)
                    .map_err(|e| e.to_string())
                    .and_then(|a| a.to_value().map_err(|e| e.to_string()))
                {
                    Ok(v) => json(v),
                    Err(e) => err(500, e),
                }
            }
            (_, "/v1/info" | "/v1/lookup") => err(405, "method not allowed"),
            _ => err(404, format!("no such endpoint: {path}")),
        }
    }

    /// An object this store has, by its OH.
    fn object(&self, method: &tiny_http::Method, oh: &str) -> Result<Id, Reply> {
        if *method != tiny_http::Method::Get {
            return Err(err(405, "method not allowed"));
        }
        let oh = Id::parse_as(HashKind::Oh, oh).map_err(|e| err(400, e.to_string()))?;
        if !self.store.available(&oh) {
            return Err(err(404, format!("no object {oh}")));
        }
        Ok(oh)
    }

    /// `GET /v1/m/<oh>`: its manifest, the tree included (D-94: one document on the wire).
    fn manifest(&self, method: &tiny_http::Method, oh: &str) -> Reply {
        let oh = match self.object(method, oh) {
            Ok(oh) => oh,
            Err(r) => return r,
        };
        match self.store.wire_manifest(&oh) {
            Ok(m) => json(Value::Object(m)),
            Err(e) => err(500, e.to_string()),
        }
    }

    /// `GET /v1/o/<oh>?offset=N`: its content stream from byte N (D-49), zstd-compressed if
    /// the client accepts it (D-51; N still counts uncompressed bytes).
    fn content(&self, method: &tiny_http::Method, oh: &str, query: &str, zstd: bool) -> Reply {
        let oh = match self.object(method, oh) {
            Ok(oh) => oh,
            Err(r) => return r,
        };
        let mut offset = 0;
        for kv in query.split('&').filter(|kv| !kv.is_empty()) {
            match kv.split_once('=') {
                Some(("offset", n)) => match n.parse() {
                    Ok(n) => offset = n,
                    Err(_) => return err(400, format!("bad offset {n:?}")),
                },
                _ => return err(400, format!("unknown parameter {kv:?}")),
            }
        }
        let opened = self
            .store
            .tree(&oh)
            .map_err(|e| e.to_string())
            .and_then(|node| {
                let root = self.store.mount_source(&oh).map_err(|e| e.to_string())?;
                Ok((node, root))
            });
        let (node, root) = match opened {
            Ok(x) => x,
            Err(e) => return err(500, e),
        };
        if offset > node.total_size() {
            return err(
                416,
                format!("offset {offset} beyond the end ({})", node.total_size()),
            );
        }
        let stream = archive::ContentReader::new(&root, &node, offset);
        let body = match zstd {
            true => match zstd::stream::read::Encoder::new(stream, ZSTD_LEVEL) {
                Ok(z) => Body::Zstd(Box::new(z)),
                Err(e) => return err(500, format!("zstd: {e}")),
            },
            false => Body::Stream(
                Box::new(stream),
                archive::ContentReader::len_from(&node, offset),
            ),
        };
        Reply { status: 200, body }
    }

    /// Hits are claims whose outputs this store has; they come signed, with the
    /// runtime closure of their outputs.
    pub fn lookup(&self, ihs: &[Id]) -> Result<LookupAnswer, Report<StoreError>> {
        let mut a = LookupAnswer::default();
        for (ih, r) in self.store.lookup_many(ihs)? {
            if !r.outputs.values().all(|oh| self.store.available(oh)) {
                continue;
            }
            let sigs = vec![self.key.sign_claim(&ih, &r.outputs)];
            for oh in self.store.closure(r.outputs.values().copied())? {
                if let std::collections::btree_map::Entry::Vacant(e) = a.objects.entry(oh) {
                    e.insert(self.object_info(&oh)?);
                }
            }
            a.hits.insert(
                ih,
                Claim {
                    outputs: r.outputs,
                    conflicted: r.conflicted,
                    sigs,
                },
            );
        }
        Ok(a)
    }

    fn object_info(&self, oh: &Id) -> Result<ObjectInfo, Report<StoreError>> {
        let m: BTreeMap<String, Value> = self.store.manifest(oh)?;
        let n = |k: &str| match m.get(k) {
            Some(Value::Int(n)) if *n >= 0 => *n as u64,
            _ => 0,
        };
        Ok(ObjectInfo {
            size: n("size"),
            files: n("files"),
            refs: self.store.refs(oh)?,
            nix_refs: self.store.nix_refs(oh)?,
        })
    }
}
