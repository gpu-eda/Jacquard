// Messages from $display and $write, for scripts/ci/sim_rtl_check.sh.
module display (
    input  logic        clk,
    input  logic        reset,
    input  logic        en,
    input  logic [15:0] a,
    input  logic [15:0] b,
    output logic [15:0] total
);
    logic [15:0] held;
    logic [95:0] history;  // never reset

    always_ff @(posedge clk) begin
        if (reset) total <= 0;
        else if (en) total <= a + b;
        history <= {history[79:0], a};

        // The sum is also the D input of a flop that is only sometimes enabled.
        $display("%0t: sum=%h %0d total=%d held=%h", $time, a + b, $signed(a + b), total, held);
        // Wider than one GEM_DISPLAY cell, with a constant before the signals.
        $display("  history %h %0d {%b} %o", history, {2'd2, a[7:0]}, a, b);
        if (en) $write("  [%5d|%-5d|%05d|%8h]", a, a, a, a);
        if (en) $write(" (* %c *) 100%% \"µs\"\n", {1'b0, 7'd65 + 7'(a[3:0])});
        for (int i = 0; i < 4; i++) if (a[i]) $display("  bit %0d", i);
    end
    always_ff @(negedge clk) held <= total;

    // The same message at the same times, from two instances that Yosys could merge.
    same one (.clk, .up(a[7:0] + 8'd1));
    same two (.clk, .up(-(~a[7:0])));
endmodule

module same (input logic clk, input logic [7:0] up);
    always_ff @(negedge clk) if (up[1]) $display("  same %0d", up);
endmodule
