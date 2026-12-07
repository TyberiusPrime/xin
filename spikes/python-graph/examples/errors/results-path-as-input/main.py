import xin

plot = xin.build("plot", script=t"echo x > fig.pdf")
xin.build("paper", script=t"cp {plot / 'fig.pdf'} .")
