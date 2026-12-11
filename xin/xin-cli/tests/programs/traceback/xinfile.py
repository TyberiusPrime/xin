import xin


def mass(row):
    total = 1
    return total + int(row["m"])


try:
    mass({"m": "NA"})
except ValueError as e:
    raise RuntimeError("bad row") from e
