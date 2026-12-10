import time

import xin

xin.build("stamp", script=t"echo {time.time()} > t.txt")
