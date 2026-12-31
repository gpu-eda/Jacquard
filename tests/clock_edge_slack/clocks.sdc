create_clock -name clk -period 10 [get_ports clk]
create_generated_clock -name div -source [get_ports clk] -divide_by 2 [get_pins divider/Q]
create_generated_clock -name divn -source [get_ports clk] -edges {2 4 6} [get_pins divider_n/Q]
set_propagated_clock [all_clocks]
