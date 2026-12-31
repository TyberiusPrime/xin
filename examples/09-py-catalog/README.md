# 09: a tool catalog

`lib/tools.py` offers tools as functions. Inside `under` a tool's id is below the prefix
(`count/a/tools/gawk`), but it is the same recipe everywhere, so it is built once. `lib/count.py` uses the catalog, twice under
prefixes and once at the top. Only what the default export needs is built: the catalog's
unused tools are not.

```sh
xin build
```
