// A latch, which scripts/ci/sim_rtl_check.sh expects to be refused.
module latch (
    input  logic       clk,
    input  logic       en,
    input  logic [3:0] d,
    output logic [3:0] q
);
    logic [3:0] held;
    always @*
        if (en) held = d;
    always_ff @(posedge clk) q <= held;
endmodule
