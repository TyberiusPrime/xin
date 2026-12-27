import xin
from xin._core import STATE

sh = xin.with_base(xin.literal("base", "b"))
opts = {"min-q": 1, "min_q": 2}
job = sh.build("j", script=t"{opts['min-q']:env} {opts['min_q']:env} {opts['min-q']:env}", export=True)
fields = STATE.effective(STATE.nodes[job.id])
assert fields["env"] == {"p_opts_min_q": "1", "p_opts_min_q_2": "2"}, fields
assert fields["script"] == '"$p_opts_min_q" "$p_opts_min_q_2" "$p_opts_min_q"\n', fields
