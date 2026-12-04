# 03: fetching

Three ways to get the same upstream file (octocat/Hello-World):

- `dl/readme`: a single file by URL;
- `dl/tarball`: a GitHub archive, unpacked (`"unpack": "tar", "strip": 1`);
- `dl/repo`: a git checkout of branch `master`.

None of them gives a hash. The first build downloads them and pins what it got in `xin.lock`
(sha256 for URLs, the commit for git): *trust on first use*.

```sh
xin build
cat xin-results/compare/out/verdict.txt
xin lock list
xin build                       # "in store": no network at all
xin log dl/repo                 # the git commands that ran
```

Note that `dl/tarball` and `dl/repo` have the same object hash: same content, however it got here.

Things to try:
- Put `"sha256": "<the pin from xin.lock>"` into `dl/readme`. It's now pinned by the graph and
  needs no lock entry; a mirror URL with the same hash is a cache hit.
- Change the sha256 to something wrong, `xin store rm .xin/store` and build: a hard error.
- `xin lock update dl/repo`: forget the pin; the next build pins the branch's current commit.
- `"rev": "<commit>"` pins a git node in the graph itself.
