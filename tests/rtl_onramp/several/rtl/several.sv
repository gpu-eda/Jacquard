`include "width.svh"
// The ports of display.sv, to use its stimulus.
module several
    import math::*;
(
    input  logic              clk,
    input  logic              reset,
    input  logic              en,
    input  logic [`WIDTH-1:0] a,
    input  logic [`WIDTH-1:0] b,
    output logic [`WIDTH-1:0] total
);
    logic [`WIDTH-1:0] swapped;
    swap swap_b (.in(b), .out(swapped));
    accumulator sum (.clk, .reset, .en, .value(mix(a, swapped)), .total);
endmodule
