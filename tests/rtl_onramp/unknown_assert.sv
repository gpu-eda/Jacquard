// Assertions of a flop that is never set, for scripts/ci/sim_rtl_check.sh. As in Verilog,
// an unknown value fails its assertion, but an unknown condition doesn't reach one.
module unknown_assert (
    input  logic       clk,
    input  logic       rst_n,
    output logic [3:0] count
);
    logic never_set;
    always_ff @(posedge clk) begin
        count <= rst_n ? count + 1 : 0;
        if (count == 15 && !rst_n) never_set <= count[0];
        if (rst_n && count == 3) assert (!never_set);
        if (rst_n && count == 4) if (!never_set) assert (0);
    end
endmodule
