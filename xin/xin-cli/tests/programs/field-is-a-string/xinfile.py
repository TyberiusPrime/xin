import xin

sh = xin.with_base(xin.literal("base", "b"))
for field, value in [("argv", "true"), ("outputs", "bam"), ("env", ["A=1"]), ("inputs", [sh.base])]:
    script = {} if field == "argv" else {"script": "true"}
    try:
        sh.build("j", **script, **{field: value})
    except xin.XinError as e:
        print(e)
sh.build("j", script="true").set(outputs="bam")
