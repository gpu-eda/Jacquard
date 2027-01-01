// Outputs that logic alone connects to an input, for scripts/ci/sim_rtl_check.sh (#348).
module direct (
    input  logic       clk,
    input  logic       slow,
    input  logic       write,
    input  logic [7:0] a,
    input  logic [7:0] b,
    input  logic [1:0] address,
    output logic [7:0] sum,
    output logic [7:0] read,
    output logic       gated,
    output logic [7:0] total
);
    logic [7:0] mem [0:3];
    logic       enable = 0;
    initial begin
        total = 8'h81;
        for (int i = 0; i < 4; i++) mem[i] = 8'(i);
    end

    always_ff @(posedge clk) begin
        total <= total + a;
        if (write) mem[a[1:0]] <= b;
    end
    always_ff @(posedge slow) enable <= ~enable;

    assign sum = (total ^ a) + b;
    assign read = mem[address];
    assign gated = clk & enable;
endmodule
