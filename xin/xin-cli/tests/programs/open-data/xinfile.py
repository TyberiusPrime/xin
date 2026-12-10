import csv

# Data isn't read directly: it comes in as a node (D-67).
with open("samples.tsv") as f:
    rows = list(csv.DictReader(f, delimiter="\t"))
