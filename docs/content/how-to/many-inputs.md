---
title: Pass thousands of inputs to one job
weight: 23
---

# Pass thousands of inputs to one job

A list of inputs is put into the job's environment, `$in_<name>`, as paths separated by
spaces. Linux limits the size of the environment, and a list of more than about 1,500 inputs
doesn't fit. xin tells you when that happens.

Keep such lists out of the environment:

```python
sh.build("merge", script=xin.ingest("scripts/merge.sh"), inputs={"parts": parts}, list_env=False)
```

With `list_env=False`, lists and dicts of inputs are only in `/etc/xin/inputs.json`
(`$XIN_INPUTS`). Read them from there:

```sh
jq -r '.parts[].path' "$XIN_INPUTS" | xargs cat > merged.txt
```

Python, R and Perl builders read inputs from that file anyway, so for them nothing changes.

Long inline shell scripts that name every input also hit the limit; put the script into a
file (`script=xin.ingest("scripts/merge.sh")`).
