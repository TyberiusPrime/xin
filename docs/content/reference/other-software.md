---
title: Interaction with other software
weight: 70
---

# Interaction with other software

What other software needs to know about xin's files, and what to tell it. One section per
program.

## sshfs

Sshfs (client) by default refuses to follow relative symlinks with ../, 
and Xin stores and outputs require them.

You now have two options:

a) pass `-o follow_symlinks` to sshfs, in which case sshfs will resolve the 
symlinks on the server side. They will look like regular files to the clients.

b) pass "-o no_confine_symlinks". Sshfs stops blocking relative
and absolute symlinks, leaving you vulnerable to crafted symlink attacks.

There's also 'transform_symlinks', which rewrites absolute paths into relative
ones, but that leads to ../ paths which the default conform_symlinks then rejects.


