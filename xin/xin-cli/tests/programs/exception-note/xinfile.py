try:
    int("NA")
except ValueError as e:
    e.add_note("in samples.tsv:\nline 3")
    raise
