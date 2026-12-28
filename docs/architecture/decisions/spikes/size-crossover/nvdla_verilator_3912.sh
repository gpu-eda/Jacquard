set -e
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null; apt-get install -y -qq perl libyaml-perl libio-tee-perl libxml-simple-perl libcapture-tiny-perl default-jre-headless build-essential python clang git autoconf flex bison libfl-dev ca-certificates time >/dev/null 2>&1
( git clone -q --depth 1 -b v3.912 https://github.com/verilator/verilator /v 2>/dev/null; cd /v; autoconf; ./configure >/dev/null; make -j6 >/out/verilator-build.log 2>&1; make install >/dev/null 2>&1; verilator --version ) &
cp -r /hw /w; cd /w
printf '%s\n' "PROJECTS := nv_small" "USE_DESIGNWARE := 0" "DESIGNWARE_DIR :=" "CPP := /usr/bin/cpp" "GCC := /usr/bin/gcc" "CXX := /usr/bin/g++" "PERL := /usr/bin/perl" "JAVA := /usr/bin/java" "SYSTEMC :=" "PYTHON := /usr/bin/python" "VERILATOR := verilator" "CLANG := clang" > tree.make
./tools/bin/tmake -build vmod > /out/tmake18.log 2>&1 || { tail -30 /out/tmake18.log; exit 1; }
wait
echo "-I../../outdir/nv_small/vmod/rams/model" >> verif/verilator/verilator_nv_small.f
T=pdp_16x6x16_4x2_split_max_int8_0; cd verif/verilator
build() { make "$@" ../../outdir/nv_small/verilator/VNV_nvdla; }
make ../../outdir/nv_small/verilator/test/$T/trace.bin TEST=$T > /out/trace.log 2>&1 || { tail -20 /out/trace.log; exit 1; }
build VMAKE_PARAMS="LINK=clang++" > /out/shipped.log 2>&1 || { tail -20 /out/shipped.log; exit 1; }
cp ../../outdir/nv_small/verilator/VNV_nvdla /out/shipped
grep -m1 "clang++.*VNV_nvdla.cpp" /out/shipped.log | cut -c1-250
rm -rf ../../outdir/nv_small/verilator/*.* ../../outdir/nv_small/verilator/VNV_nvdla
build VERILATOR_PARAMS="--compiler clang -O3 --x-assign fast --noassert" VMAKE_PARAMS="LINK=clang++ OPT_FAST=-O3 OPT_SLOW=-O1" > /out/opt.log 2>&1 || { tail -20 /out/opt.log; exit 1; }
cp ../../outdir/nv_small/verilator/VNV_nvdla /out/opt
cp -r ../../outdir/nv_small/verilator/test/$T /out/test; cd /out/test
for r in 1 2 3; do for b in shipped opt; do
  /usr/bin/time -f "$b %e s" /out/$b trace.bin > /out/$b.txt; tail -2 /out/$b.txt | tr '\n' ' '; echo; done; done 2>&1
