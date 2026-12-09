import xin

tools = xin.ingest("tools", "tools")
# Which language does `bin/run` speak? (lang= says it.)
run = tools.builder("bin/run")
