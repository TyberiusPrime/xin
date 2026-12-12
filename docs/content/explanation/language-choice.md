---
title: "Why Python"
weight: 80
---

# Why Python

We need a language with
    
- async (or another easy way to handle 'import-from-derivation' that does not stop the world)
- good multi line strings, with flexible substitution, and 'raw-like'
- embeddable, with the option to inject xin's API.
- fast / low latency evaluation
- 'good' error messages

Bonus points if it's not too exotic, so we already have LSP and editor support,
and type safety would also be nice.

Our advantage is that by proper sandboxing, we can turn any language
into a pure enough version - no need to insist on something strictly functional.

And that boils down to a surprisingly small list.

Languages we considered:

- nix-lang: No async, IDF stops eval until it's returned, no type safety, good
strings. Fast because it's lazy.

- rust: Only basic string templating (but multi line). 
Compiler needs 100s of milliseconds to get going. Hard to embed.

- rune lang: async, felt low latency. Rust like syntax, with generators!.
Failed on string interpolation and was somewhat immature (spurious warnings).

- gleam: not embeddable, no host functions. Needs js runtime. No raw strings.

- nickel: no async, no host functions, no embedding. Otherwise this might have been a good idea.

- javascript/typescript: ?

- R: haha.

- something custom: very exotic. Lot's of effort. Not the project's goal.


Python on the other hand checks every box:

- it's got mature async.
- it's template strings (`t-strings`) are a fantastic match
- it's trivial to embed & extend using PYO3
- it's latency is essentially fine 
- the error messages aren't rust level, but very useful
- it's a lingua franca, with excellent editor and LSP support.
- it's got duck typing.

It's only drawback here is that it's not functional.

It's got a couple of language warts. 

- implicit string concatenation: We simply forbid this in xin scripts.
- package management: We don't support the myriad of python packages out there.
For now, our packages are plain python modules.
- functions defined in a loop bind the first version of outer variables': TODO
- a large standard library with 'batteries included'. We simply cut this down to size, 
  and remove things that won't be useful for xin.




