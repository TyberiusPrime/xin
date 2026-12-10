import xin

args = ["-n" "-v"]  # a missing comma
xin.build("a", argv=["/bin/sh", "-c", "true"])
