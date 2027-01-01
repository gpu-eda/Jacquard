// An assertion that fails and a $display in cosim, for scripts/ci/sim_rtl_check.sh.
module cosim_events (
    input  logic       clk,
    input  logic       rst_n,
    output logic [3:0] count
);
    always_ff @(posedge clk)
        if (!rst_n) count <= 0;
        else begin
            count <= count + 1;
            assert (count != 3);
            if (count[1:0] == 0) $display("%0t count %0d", $time, count);
        end
endmodule
