// Makes display_stimulus.vcd and expected/display.txt:
//   iverilog -g2012 -o /tmp/ref display_tb.v display.sv && vvp -n /tmp/ref | grep -v ^VCD
`timescale 1ns / 1ns
module tb;
    reg clk = 0, reset = 1, en = 0;
    reg [15:0] a = 0, b = 0;
    wire [15:0] total;
    integer i;
    display dut (.clk(clk), .reset(reset), .en(en), .a(a), .b(b), .total(total));
    always #5 clk = ~clk;
    initial begin
        $dumpfile("display_stimulus.vcd");
        $dumpvars(1, tb);
        for (i = 0; i < 24; i = i + 1) begin
            @(negedge clk);
            #1 reset = i < 2;
            en = $random;
            a = $random;
            b = $random;
        end
        #7 $finish(0);
    end
endmodule
