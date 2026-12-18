---
title: "Differences to nix"
weight: 89
---
# Differences to Nix

Xin's design deliberately explores different design niches than nix did.
And that's because it's focus is different.
Nix builds software in a reproducible manner.
Xin focus is on reproducible and flexible data analysis.

Nix is shaped by the requirement to build existing software.
It uses an absolute store path, making sure that software packages 
can find each other. It rebuilds everything downstream on any change,
because for software, that's the right thing to do anyway.

Xin is shaped similarity. Scientific analysis is, in essence, if you squint enough, a convoluted
directed a-cyclic graph of data transformation. And some of these steps are shared
between many analysis, and some require gigabytes to terabytes of input data.
Hence Xin must support multiple stores and link things together by relative paths
(and further indirection between stores), and allow links to data outside a store (pinned of course, 
like a download). Xin is also inherently content-addressed, and a node that evaluates to it's previous 
output does not trigger a rebuild of downstream nodes. 

Nix doesn't track what was build when. It doesn't even know in what order objects came into it's store. 
For science, this is a core requirement, and Xin tracks everything very carefully.

Nix has it's own language, often referred to as nix-lang. It's functional, elegant, and well matched to describing software build processes decleratively. The primtives the nix community have worked out compose very well.
Alas it's encumbered by a suboptimal stdlib, soft type checking, it stops all evaluation when 'import-from-derivation' happens, and 
is prone to pages of back-traces hiding errors well.
Xin uses Python. That's imperative, has a good stdlib (even if Xin offers only a subset of it), supports async to hide 'import-from-derivation'
and has decent back-traces and error messages. It's unclear what the correct composable primitives will look like. 



## Minor differences

- xin always keeps going when jobs fail.




