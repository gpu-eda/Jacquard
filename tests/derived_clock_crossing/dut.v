// Signals crossing between a clock and clocks divided from it on the die.
//
// `D is the delay of the data flops. The dividers have none, so a crossing sees
// the value from before the shared edge, as on a chip that meets hold timing.
`ifndef D
`define D
`define KILL_D
`endif
module derived_clock_crossing(
    input  wire       clk,
    input  wire       rst_n,
    output wire       clkdiv,        // clk / 2, from the rising edge
    output wire       clkdiv_n,      // clk / 2, from the falling edge
    output wire       clkdiv4,       // clkdiv / 2
    output reg  [2:0] fast,          // counts clk rising edges
    output reg  [2:0] on_rise,       // samples fast on clkdiv rising
    output reg  [2:0] on_fall,       // samples fast on clkdiv falling
    output reg  [2:0] on_rise_n,     // samples fast on clkdiv_n rising
    output reg  [2:0] on_rise4,      // samples fast on clkdiv4 rising
    output reg  [2:0] back           // samples on_rise on clk rising
);
    reg div, divn, div4, kill;
    reg [3:0] n;

    // Clear the divider for one cycle while its output is high. That makes a
    // falling edge of clkdiv which no clk edge causes.
    always @(posedge clk or negedge rst_n) if (!rst_n) n <= 4'd0; else n <= `D n + 4'd1;
    always @(posedge clk or negedge rst_n) if (!rst_n) kill <= 1'b0; else kill <= `KILL_D (n == 4'd8);
    wire div_rst_n = rst_n & ~kill;

    always @(posedge clk or negedge div_rst_n) if (!div_rst_n) div <= 1'b0; else div <= ~div;
    always @(negedge clk or negedge rst_n) if (!rst_n) divn <= 1'b0; else divn <= ~divn;
    always @(posedge div or negedge rst_n) if (!rst_n) div4 <= 1'b0; else div4 <= ~div4;
    assign clkdiv = div;
    assign clkdiv_n = divn;
    assign clkdiv4 = div4;

    always @(posedge clk or negedge rst_n) if (!rst_n) fast <= 3'd0; else fast <= `D fast + 3'd1;
    always @(posedge div or negedge rst_n) if (!rst_n) on_rise <= 3'd0; else on_rise <= `D fast;
    always @(negedge div or negedge rst_n) if (!rst_n) on_fall <= 3'd0; else on_fall <= `D fast;
    always @(posedge divn or negedge rst_n) if (!rst_n) on_rise_n <= 3'd0; else on_rise_n <= `D fast;
    always @(posedge div4 or negedge rst_n) if (!rst_n) on_rise4 <= 3'd0; else on_rise4 <= `D fast;
    always @(posedge clk or negedge rst_n) if (!rst_n) back <= 3'd0; else back <= `D on_rise;
endmodule
