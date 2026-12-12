# 01: pipeline, caching and early cutoff

`raw/samples` ingests `data/samples.tsv`; `groups` and `means` both read it; `report` combines them.

```sh
xin build                       # 3 built
xin build                       # everything cached
cat xin-results/report/report.md
```

Now change the data in a way that doesn't change the results: write `7.40` instead of
`7.4` for s5.

```sh
sed -i 's/7\.4$/7.40/' data/samples.tsv
xin build                           # raw/samples changed → groups and means rebuild,
                                    # their outputs are identical ("same output as before")
                                    # → report is cached (early cutoff)
xin snapshot diff HEAD~1            # what changed between the last two builds, by job
xin job history means               # the job over time: new recipe, same output
xin job log report                  # the stderr of the run that made report's output
xin snapshot bookmark first-try HEAD~1  # name a snapshot; `xin snapshot show first-try`
```

Change a value for real (e.g. s1 to `5.0`) and `means` and `report` get new outputs;
`xin job history report` marks the change with `*`.
