---
title: Download data
weight: 12
---

# Download data

Jobs have no network. Downloads are `fetch` nodes: xin downloads them itself and checks
what it got.

## A file

```python
genome = xin.fetch("ref/genome", url="https://example.org/genome.fa.gz")
```

Without a hash, the first download is pinned: its SHA-256 goes into `xin.lock`, and every
later download must match it (*trust on first use*). If the upstream file changes, the fetch
fails instead of silently giving you other data.

Better, give the hash the provider publishes:

```python
genome = xin.fetch("ref/genome", url="https://example.org/genome.fa.gz", sha256="9f86d0…")
```

Then the graph itself says what the data is, and nothing needs to be in the lock. To get a
pin into the graph, copy it from `xin lock show <job>`.

Jobs see the file under its name, `…/genome.fa.gz`, taken from the URL. If the URL has no good
one (`…/download?id=17`), give it:

```python
genome = xin.fetch("ref/genome", url="https://example.org/download?id=17", name="genome.fa.gz")
```

A new name doesn't download the file again, but the jobs that use it run again.

## A file with mirrors

```python
pkg = xin.fetch("src/pkg", url=[
    "https://cran.r-project.org/src/contrib/pkg_1.0.tar.gz",
    "https://cran.r-project.org/src/contrib/Archive/pkg/pkg_1.0.tar.gz",
])
```

They're tried in order until one downloads; the pin holds for all of them. The URLs aren't
part of the data's identity: moving to another mirror with the same content changes nothing, as
long as the file is called the same (it is named after the first URL; `name=` fixes the name).

A URL that downloads other content than the pin fails the download: the next one isn't
tried, as a mirror that serves something else is worth knowing about. The error names the
URL; if the others still serve the pinned content, take it out of the list.

## A server that turns xin away

xin says it is `xin/<version>`. Some servers refuse that, or want a header a browser would
send:

```python
data = xin.fetch(
    "ref/annotation",
    url="https://example.org/files/annotation.gtf.gz",
    user_agent="Mozilla/5.0 (X11; Linux x86_64)",
    headers={"Referer": "https://example.org/files/"},
)
```

Both work for `git=` too. They aren't part of the pin: changing them downloads nothing again.
Don't put tokens in `headers`: they show up in the graph and in `xin job log`.

## A server that refuses many requests at once

xin downloads from one server one file at a time, so a server that limits requests per client
isn't asked for many at once. Fetches from other servers run meanwhile. A server that allows
more:

```python
xin.project.configure_fetch("data.example.org", concurrent=3)
```

A server that still refuses one download right after another wants a pause between them:

```python
xin.project.configure_fetch("data.example.org", delay="2s")
```

Each download from it then starts two seconds after the last one ended.

The host is the one in the URLs, and is matched exactly: `files.example.org` is another one.
At most four fetches run in all. A [netbuild](network-jobs.md#name-the-server-it-downloads-from)
that downloads from the same server can take its turn with them (`hosts=`).

## An archive, unpacked

```python
src = xin.fetch("src/tool", url="https://example.org/tool-2.1.tar.gz", unpack="tar", strip=1)
ref = xin.fetch("ref/atlas", url="https://example.org/atlas-v3.zip", unpack="zip")
```

The output is then a directory with the archive's contents instead of the downloaded file.
`unpack="tar"` reads any compression the host's `tar` does (`.tar.gz`, `.tar.xz`, `.tar.zst`,
…); `unpack="zip"` reads zip archives (xin unpacks those itself, no `unzip` needed).

`strip=1` drops the top directory, as `tar --strip-components=1` does: `tool-2.1/bin/tool`
becomes `bin/tool`. Look inside an archive first (`tar -tf`, `unzip -l`) to see whether it has
one.

A `sha256` is the hash of the archive as downloaded.

## A compressed file, decompressed

```python
genome = xin.fetch("ref/genome", url="https://example.org/GRCh38.fa.gz", unpack="decompress")
```

The output is the decompressed file, `GRCh38.fa`; the `.gz` isn't kept. gzip,
bgzip, bzip2, xz and zstd are recognised by the file's first bytes, whatever the URL ends in.
The `sha256` is still that of the compressed download.

To get another compression (a bgzipped file for an index, say), fetch the file as it is,
mark it `ephemeral=True`, and recompress in a job: xin only decompresses, since a compressor's
output can change between versions. The download is then removed once the job is done
(see [Free space](../free-space/)).

## A git repository

```python
repo = xin.fetch("src/lib", git="https://github.com/example/lib.git", rev="v1.4.0")
repo = xin.fetch("src/lib", git="https://github.com/example/lib.git", rev="main", submodules=True)
```

A branch or tag is pinned to its commit on first use; a commit hash in `rev` pins it in the
graph.

## Get a newer version

When a pinned URL or branch should be fetched again:

```console
$ xin lock update src/lib
$ xin build
```

If the content came out the same, nothing downstream runs.

## Behind the scenes

- `xin job log src/lib` shows what the fetcher did (the git commands, for example).
- Two nodes that fetch the same URL share one pin; renaming a node keeps its pin.
- A download whose pin is known is taken from a shared store or a cache server that has it,
  before its URL is tried: URLs go away, the servers keep what was used (see
  [Share results](../shared-store/) and [Use a cache server](../cache-server/)).
- A pinned download that only jobs use isn't downloaded while none of them has to run: it
  shows as `known`, and comes (from a server, else its URL) when one does.
- For what xin can't download (other version control systems, a lookup that needs a
  program), use a [network job](../network-jobs/).
