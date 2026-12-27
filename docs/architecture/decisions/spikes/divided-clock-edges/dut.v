// `D and `Q are the divider and data flop delays: set both with -D (see run.sh).
`timescale 1ps/1ps
// Signals crossing between a clock and its own on-die divide-by-2.
module div2_crossing_dut(
    input  wire       clk,
    input  wire       rst_n,
    output wire       clkdiv,
    output wire [1:0] fast,      // counts clk rising edges
    output wire [1:0] slow,      // samples fast on clkdiv rising
    output wire [1:0] slow_n,    // samples fast on clkdiv falling
    output wire [1:0] back,      // samples slow on clk rising
    output wire       fell       // toggles on clkdiv falling, never reset by rst_n
);
    reg div;
    reg [1:0] f, s, n, b;
    reg t = 1'b0;
    always @(posedge clk or negedge rst_n) if (!rst_n) div <= 1'b0; else div <= `D ~div;
    always @(posedge clk or negedge rst_n) if (!rst_n) f <= 2'd0; else f <= `Q f + 2'd1;
    always @(posedge div or negedge rst_n) if (!rst_n) s <= 2'd0; else s <= `Q f;
    always @(negedge div or negedge rst_n) if (!rst_n) n <= 2'd0; else n <= `Q f;
    always @(posedge clk or negedge rst_n) if (!rst_n) b <= 2'd0; else b <= `Q s;
    always @(negedge div) t <= `Q ~t;
    assign clkdiv = div; assign fast = f; assign slow = s; assign slow_n = n; assign back = b; assign fell = t;
endmodule
