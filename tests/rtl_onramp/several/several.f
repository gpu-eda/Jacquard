// RTL in several files, for scripts/ci/sim_rtl_check.sh.
+incdir+include
+define+STEP=$clog2(8)
rtl/math.sv   // a package goes before the files that import it
rtl/accumulator.sv
rtl/several.sv
-F ip/ip.f  // the list has more than 3 files, which slang would read in threads
