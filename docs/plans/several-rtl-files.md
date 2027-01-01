# RTL in several files

**Status:** Proposed

**Goal:** simulate RTL that is split over several files, with include folders and defines, without joining it by hand first. This is for built-in synthesis.

## What the user does

Give a file list in place of the design:

```
jacquard sim chip.f input.vcd output.vcd 1
```

`chip.f` is the list that other simulators take:

```
+incdir+include
+define+WIDTH=8
rtl/pkg.sv
rtl/top.sv
```

- Paths are relative to the list's folder. Lists can include others with `-F`.
- `sim` and `cosim` take it. There are no new options, and one file works as before.
- It supports `+incdir+`, `-I`, `+define+`, `-D`, `-F` and comments. Anything else in the list is an error that names the line.

Separate `-I` and `-D` options were left out. They would do the same in a second way, and a list with two lines covers them.

## How it works

1. `src/synth.rs` reads the list. `read_slang` can read one too, but Jacquard has to know the files for its cache.
2. It copies each listed file, and every file in the include folders, into the folder that Yosys can see. They keep their paths, so errors and source lines show the user's own names.
3. The cache key covers the names and contents of the copied files. Yosys can't read any others, so a change can't be missed.

yosys-slang's list of the files it read (`--Mall`) would be smaller, but the pinned build doesn't write it.

## Done when

- A CI test simulates a design with a package, an include folder and a define, and checks its outputs.
- Changing only an included file causes a new synthesis.
- A missing file, and an unknown line in the list, give clear errors.
- An error in the RTL names the user's file and line.
- `docs/accepted-rtl.md` describes it, and this plan is deleted.
