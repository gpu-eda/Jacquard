// A FIFO with a block memory, a small memory with an asynchronous read, assertions and a $display, for scripts/ci/sim_rtl_check.sh.
module fifo (
    input  logic       clk,
    input  logic       reset,
    input  logic       push,
    input  logic       pop,
    input  logic [7:0] data_in,
    output logic [7:0] data_out,
    output logic [7:0] next_out,
    output logic [9:0] used,
    output logic [7:0] steps = 8'h55
);
    logic [7:0] mem [0:511];
    logic [8:0] head, tail;

    always_ff @(posedge clk) begin
        if (push) mem[head] <= data_in;
        data_out <= mem[tail];
    end

    // The newest 8 entries, so that the next one can be read at once.
    logic [7:0] recent [0:7];
    always_ff @(posedge clk) if (push) recent[head[2:0]] <= data_in;
    assign next_out = recent[tail[2:0]];

    always_ff @(posedge clk)
        if (reset) begin
            head <= 0;
            tail <= 0;
            used <= 0;
        end else begin
            head <= head + 9'(push);
            tail <= tail + 9'(pop);
            used <= used + 10'(push) - 10'(pop);
            if (pop) $display("pop %h", data_out);
            assert (!(pop && used == 0));
            assert (used < 6);
        end

    // Never reset, so it counts from its initial value.
    always_ff @(posedge clk) steps <= steps + 1;

    // On the falling edge, and without a clock. Each fails at one value of `used`.
    always_ff @(negedge clk) assert (used != 3);
    always_comb assert (used != 4);
endmodule
