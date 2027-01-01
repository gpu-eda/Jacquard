// Makes direct_stimulus.vcd. The inputs change at any time.
`timescale 1ns / 1ps
module tb;
  reg clk = 0, slow = 0, write = 0;
  reg [7:0] a = 1, b = 2;
  reg [1:0] address = 0;
  wire [7:0] sum, read, total;
  wire gated;
  direct dut (clk, slow, write, a, b, address, sum, read, gated, total);
  always #5 clk = ~clk;
  always #17.5 slow = ~slow;
  initial begin
    $dumpfile("direct_stimulus.vcd");
    $dumpvars(0, dut);
    #2;
    repeat (60) begin
      #($urandom % 4 + 0.25);
      if ($urandom % 2) a = $urandom;
      if ($urandom % 3 == 0) b = $urandom;
      address = $urandom;
      write = $urandom;
    end
    $finish;
  end
endmodule
