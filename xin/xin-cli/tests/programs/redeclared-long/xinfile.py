import xin

common = "samtools sort --threads 4 --reference genome.fa --output-fmt cram input.bam " * 2
xin.literal("run", common + "> a.cram")
xin.literal("run", common + "> b.cram")
