`timescale 1ps/1ps
module tb;
  reg clk = 0, rst_n = 0; integer rc;
  wire d, t; wire [1:0] f, s, n, b;
  div2_crossing_dut u(clk, rst_n, d, f, s, n, b, t);
  always #7812 clk = ~clk;
  task row; $display("  %b    %0d    %0d     %0d      %0d     %b", d, f, s, n, b, t); endtask
  initial begin
    if (!$value$plusargs("reset=%d", rc)) rc = 4;
    $display("  div fast slow slow_n back fell");
    repeat (rc) @(negedge clk);
    #100 rst_n = 1; repeat (9) begin @(negedge clk); row; end
    $display("  reset while div=%b", d); rst_n = 0; #100 row; rst_n = 1;
    repeat (4) begin @(negedge clk); row; end
    $finish;
  end
endmodule
