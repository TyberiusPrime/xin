# 09: a tool catalog

`lib/tools.py` offers tools as functions with absolute ids (`/tools/gawk`), so a tool is one
node wherever it is used, also inside `under`. `lib/count.py` uses the catalog, twice under
prefixes and once at the top. Only what the default export needs is built: the catalog's
unused tools are not.

```sh
xin build
```
