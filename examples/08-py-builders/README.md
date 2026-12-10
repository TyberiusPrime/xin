# 08: scripts in other languages

Builders (D-63): `sh.builder(python, "bin/python3")` runs Python scripts, `perl.builder(...)`
Perl, inline as t-strings or as files (`script=xin.ingest("scripts/count.py")`, with `args=`).
In an inline script, `{samples}` is an expression of the script's language for the input's
path, and `{min_reads}` is text.

```sh
xin build
xin job show deep --script # the rendered Python script
```
