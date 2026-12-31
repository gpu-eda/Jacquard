# Write the worst setup and hold slack of every register, in picoseconds, for
# scripts/compare_slack.py. Run by OpenSTA, with these environment variables:
#   LIBERTY, VERILOG, TOP, SDC: the design, as given to opensta-to-ir. LIBERTY can be a
#                               list of files, separated by spaces
#   SDF:                        its delays, if they don't come from the library
#   OUT:                        the file to write
foreach liberty $::env(LIBERTY) { read_liberty $liberty }
read_verilog $::env(VERILOG)
link_design $::env(TOP)
if { [info exists ::env(SDF)] } { read_sdf $::env(SDF) }
read_sdc $::env(SDC)

# Slack comes in the library's time unit.
set to_ps [expr {[sta::unit_scale time] * 1e12}]
set out [open $::env(OUT) w]
# Set and reset pins have recovery and removal checks, which Jacquard doesn't do.
foreach pin [all_registers -async_pins] { set is_async([get_full_name $pin]) 1 }
foreach pin [all_registers -data_pins] {
    if { [info exists is_async([get_full_name $pin])] } continue
    set setup [get_property $pin slack_max]
    set hold [get_property $pin slack_min]
    # A pin that no clocked path reaches has no slack, or an infinite one.
    if { ![string is double -strict $setup] || abs($setup) > 1e20 } continue
    if { ![string is double -strict $hold] || abs($hold) > 1e20 } continue
    puts $out [format "%s\t%.1f\t%.1f" [get_full_name $pin] \
        [expr {$setup * $to_ps}] [expr {$hold * $to_ps}]]
}
close $out
exit
