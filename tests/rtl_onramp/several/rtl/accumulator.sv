`include "width.svh"
module accumulator (
    input  logic              clk,
    input  logic              reset,
    input  logic              en,
    input  logic [`WIDTH-1:0] value,
    output logic [`WIDTH-1:0] total
);
    `include "beside.svh"
    always_ff @(posedge clk)
        if (reset) total <= START;
        else if (en) begin
            total <= total + value;
            $display("%h + %h", total, value);
        end
endmodule
