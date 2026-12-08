import xin

xin.build("plot", outputs=["pdf", "png"], script=t"echo x > $out_pdf/fig.pdf", export=True)
