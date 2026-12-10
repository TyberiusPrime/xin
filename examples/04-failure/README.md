# 04: failures

`analyse` checks that the sum of 1..10 is 100. It's 55, so the job fails.

```sh
xin build                       # prepare and independent are built, analyse fails,
                                # plot is skipped; the view is xin-results-partial/
                                # (no plot), xin-results/ keeps the last complete one
xin job log analyse             # its stderr: "expected a sum of 100"
xin job show analyse            # its inputs and its script
xin job history analyse
xin job enter analyse           # a shell in the failed job's sandbox, outputs kept
```

Fix the check (`grep -q 55`) and build again: only `analyse` and `plot` run.
`xin snapshot diff HEAD~1` shows them going from failed/skipped to built.
