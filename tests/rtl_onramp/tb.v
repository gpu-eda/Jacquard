// Makes sim_stimulus.vcd. The inputs change on the falling edge.
module tb;
  reg clk = 0, reset = 1, push = 0, pop = 0;
  reg [7:0] data_in = 0;
  wire [7:0] data_out, next_out;
  wire [9:0] used;
  wire [7:0] steps;
  fifo dut (clk, reset, push, pop, data_in, data_out, next_out, used, steps);
  always #5 clk = ~clk;
  integer i;
  initial begin
    $dumpfile("sim_stimulus.vcd");
    $dumpvars(0, dut);
    repeat (2) @(negedge clk);
    reset = 0;
    for (i = 0; i < 8; i = i + 1) begin
      push = 1;
      data_in = 8'h3c ^ (i * 29);
      @(negedge clk);
    end
    push = 0;
    pop = 1;
    repeat (10) @(negedge clk);
    pop = 0;
    repeat (2) @(negedge clk);
    $finish;
  end
endmodule
