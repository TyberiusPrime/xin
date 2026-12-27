import xin
from xin._core import STATE

sh = xin.with_base(xin.literal("base", "b"))
text, path = "ü", ["ü"]
job = sh.build("j", script=t"{text!r:env} {text!a:env} {text:env} {path!a:env} {path:env}", export=True)
fields = STATE.effective(STATE.nodes[job.id])
want = {"p_text": "'ü'", "p_text_2": "'\\xfc'", "p_text_3": "ü", "p_path": "['\\xfc']", "p_path_2": "['ü']"}
assert fields["env"] == want, fields["env"]
