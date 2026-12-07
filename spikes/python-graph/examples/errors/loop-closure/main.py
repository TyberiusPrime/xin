import xin

checks = []
for name in ["a", "b"]:
    checks.append(lambda: xin.build(f"check/{name}", script=t"true"))
for c in checks:
    c()
