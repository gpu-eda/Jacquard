`timescale 1ns/1ps
// The two pad cells, for the one way the cut uses them: driving out, and the clock coming in.
module gf180mcu_fd_io__bi_24t(input CS, SL, IE, OE, PU, PD, A, output PAD, Y);
  buf (PAD, A);
  assign Y = 1'b0;
  initial #1 if ({OE, IE, SL} !== 3'b100) begin $display("ERROR pad tie-offs %b", {OE, IE, SL}); $finish; end
  specify (A => PAD) = (1, 1); endspecify
endmodule
module gf180mcu_fd_io__in_s(input PU, PD, PAD, output Y);
  buf (Y, PAD);
  specify (PAD => Y) = (1, 1); endspecify
endmodule
