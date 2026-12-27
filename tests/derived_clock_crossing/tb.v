// Reference run for check.py: one row just before each rising edge of clk.
`timescale 1ps/1ps
module tb;
    reg clk = 0, rst_n = 0;
    integer resets;
    wire div, divn, div4;
    wire [2:0] fast, on_rise, on_fall, on_rise_n, on_rise4, back;
    derived_clock_crossing dut(clk, rst_n, div, divn, div4, fast, on_rise, on_fall,
        on_rise_n, on_rise4, back);
    initial begin
        if (!$value$plusargs("reset=%d", resets)) resets = 4;
        $display("clkdiv clkdiv_n clkdiv4 fast on_rise on_fall on_rise_n on_rise4 back");
        repeat (resets - 1) begin #7812 clk = 1; #7812 clk = 0; end
        #7812 clk = 1;
        #7811 rst_n = 1; // cosim releases reset on the falling edge's tick
        #1 clk = 0;
        repeat (24) begin
            #7811 $display("%b %b %b %0d %0d %0d %0d %0d %0d", div, divn, div4, fast,
                on_rise, on_fall, on_rise_n, on_rise4, back);
            #1 clk = 1; #7812 clk = 0;
        end
        $finish;
    end
endmodule
