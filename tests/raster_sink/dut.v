// SPDX-License-Identifier: Apache-2.0
// A 24x12 video source for the raster sink: one pixel per two clocks, 4 bits per
// pixel, with sync and pixel data decoded combinationally from the counters.
module raster_dut (
    input  wire       clk,
    input  wire       rst_n,
    output wire       strobe,
    output wire       hsync_n,
    output wire       vsync,
    output wire [3:0] pixel,
    output wire       one
);
    reg       phase;
    reg [4:0] x;
    reg [3:0] y;
    reg [3:0] frame;

    // Reset starts in the middle of a frame, which the sink must leave out.
    always @(posedge clk or negedge rst_n)
        if (!rst_n) begin
            phase <= 1'b0;
            x     <= 5'd7;
            y     <= 4'd5;
            frame <= 4'd0;
        end else begin
            phase <= ~phase;
            if (phase) begin
                x <= (x == 5'd23) ? 5'd0 : x + 5'd1;
                if (x == 5'd23) begin
                    y <= (y == 4'd11) ? 4'd0 : y + 4'd1;
                    if (y == 4'd11) frame <= frame + 4'd1;
                end
            end
        end

    // A pixel bit that never changes, as when a design uses only some colours.
    assign one     = 1'b1;
    assign strobe  = phase;
    assign hsync_n = ~(x < 5'd3);
    assign vsync   = (y == 4'd0);
    assign pixel   = x[3:0] ^ {y[2:0], x[4]} ^ frame;
endmodule
