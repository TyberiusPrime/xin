import json, os, sys
import numpy as np

values = np.loadtxt(os.environ["in_data"], usecols=1, skiprows=1)
summary = {"n": int(values.size), "mean": round(float(values.mean()), 3), "sd": round(float(values.std(ddof=1)), 3)}
json.dump(summary, open("summary.json", "w"), indent=2, sort_keys=True)
print(f"summarized {values.size} values", file=sys.stderr)
