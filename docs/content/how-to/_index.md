---
title: How-to guides
weight: 20
bookCollapseSection: true
---

# How-to guides

Recipes for one task each. They assume you know the basics from the
[tutorials](../tutorials/); the [reference](../reference/) has every option.

In their examples, `sh` is a builder with a base bound, as the
[first tutorial](../tutorials/first-pipeline/) makes it (`sh = xin.with_base(base)`), and
[Use tools from Nix](nix-tools/#the-base-environment) shows how to make the base.

**Getting going**
- [Set up a machine](install/)
- [Start a project](start-project/)

**Inputs and tools**
- [Use tools from Nix](nix-tools/)
- [Run scripts in Python, R or Perl](other-languages/)
- [Python and R environments as of a date (xinkit)](xinkit/)
- [Get completion for your scripts' packages in the editor](editor-completion/)
- [Download data](download-data/)
- [Use large data where it is](large-data/)
- [Run a job that needs the network](network-jobs/)
- [Run a job on a GPU, or outside xin (clusters)](impure-jobs/)
- [Use a token or password in a netbuild](secrets/)

**Structuring a project**
- [Write a reusable library](library/)
- [Combine several projects](combine-projects/)
- [Give jobs CPUs and memory](resources/)
- [Run jobs on another machine](workers/)
- [Speed up many small Python jobs](fork-hosts/)
- [Pass thousands of inputs to one job](many-inputs/)
- [Preview while you write (Typst and other watchers)](own-watcher/)
- [Keep the program from waiting on reads: async/await best practices](waiting-for-reads/)

**When things go wrong**
- [Debug a failed job](debug-failed-job/)
- [Find inputs a job doesn't use](unused-inputs/)
- [Check that results are reproducible](check-reproducibility/)

**History**
- [Compare builds and go back to old results](history/)

**Stores**
- [See what a build would do](dry-run/)
- [Share results between projects](shared-store/)
- [Use a cache server](cache-server/)
- [Free disk space](free-space/)
- [Publish the store behind your results](publish/)
- [Move a project or a store](move/)
