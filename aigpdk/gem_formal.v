// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
// Techmap rules for converting yosys formal verification cells to GEM cells
//
// Usage in yosys:
//   techmap -map gem_formal.v

// Convert $check cells (assertions) to GEM_ASSERT
// $check has: TRG (trigger), EN (enable), A (condition), ARGS (format args)
// FLAVOR parameter: "assert", "assume", "cover"

(* techmap_celltype = "$check" *)
module _techmap_check (TRG, EN, A, ARGS);
    parameter TRG_WIDTH = 1;
    parameter TRG_ENABLE = 1;
    parameter [(TRG_WIDTH > 0 ? TRG_WIDTH : 1)-1:0] TRG_POLARITY = 1'b1;
    parameter PRIORITY = 0;
    parameter ARGS_WIDTH = 0;
    parameter FORMAT = "";
    parameter FLAVOR = "assert";

    input [TRG_WIDTH-1:0] TRG;
    input EN;
    input A;
    input [ARGS_WIDTH-1:0] ARGS;

    // Only map assertion-type checks (not cover statements)
    // Cover statements are for verification, not runtime checking
    generate
        if (FLAVOR == "assert" || FLAVOR == "assume") begin
            // For triggered assertions, use the trigger as clock
            // TRG[0] is the clock signal (if TRG_WIDTH >= 1)
            if (TRG_ENABLE && TRG_WIDTH >= 1) begin
                GEM_ASSERT _TECHMAP_REPLACE_ (
                    .CLK(TRG_POLARITY[0] ? TRG[0] : ~TRG[0]),
                    .EN(EN),
                    .A(A)
                );
            end else begin
                // For non-triggered assertions, tie CLK high (always active)
                GEM_ASSERT _TECHMAP_REPLACE_ (
                    .CLK(1'b1),
                    .EN(EN),
                    .A(A)
                );
            end
        end
        // Cover statements are silently dropped (not needed for simulation)
    endgenerate
endmodule

// Convert $assert cells directly
(* techmap_celltype = "$assert" *)
module _techmap_assert (A, EN);
    input A;
    input EN;

    GEM_ASSERT _TECHMAP_REPLACE_ (
        .CLK(1'b1),
        .EN(EN),
        .A(A)
    );
endmodule

// Convert $assume cells (treat as assertions for simulation)
(* techmap_celltype = "$assume" *)
module _techmap_assume (A, EN);
    input A;
    input EN;

    GEM_ASSERT _TECHMAP_REPLACE_ (
        .CLK(1'b1),
        .EN(EN),
        .A(A)
    );
endmodule

// Convert $print cells to GEM_DISPLAY
//
// A GEM_DISPLAY cell carries 32 bits of arguments on MSG_ID. A message with more gets
// several cells with the same gem_print. `src/display.rs` reads the attributes from the JSON
// that Yosys writes, and formats the message. The extra bit makes the text a number, which
// Yosys writes as it is. It changes some strings, and our netlist parser stops at a "*)".
//
// One without a clock isn't simulated: in always_comb, an initial block, or the branch of
// an asynchronous reset. Its cell never fires, and is there so that Jacquard can say so.

(* techmap_celltype = "$print" *)
module _techmap_print (TRG, EN, ARGS);
    parameter _TECHMAP_CELLNAME_ = "";
    parameter TRG_WIDTH = 1;
    parameter TRG_ENABLE = 1;
    parameter [(TRG_WIDTH > 0 ? TRG_WIDTH : 1)-1:0] TRG_POLARITY = 1'b1;
    parameter PRIORITY = 0;
    parameter ARGS_WIDTH = 32;
    parameter FORMAT = "";

    input [TRG_WIDTH-1:0] TRG;
    input EN;
    input [ARGS_WIDTH-1:0] ARGS;

    localparam CLOCKED = TRG_ENABLE && TRG_WIDTH >= 1;
    localparam CELLS = ARGS_WIDTH > 32 ? (ARGS_WIDTH + 31) / 32 : 1;
    wire [CELLS*32-1:0] args;
    wire clk, en;

    generate
        if (CLOCKED && ARGS_WIDTH > 0)
            assign args = ARGS;
        else
            assign args = 0;

        // For multi-bit triggers (e.g., {rst, clk}), use TRG[0] as the clock
        if (CLOCKED) begin
            assign clk = TRG_POLARITY[0] ? TRG[0] : ~TRG[0];
            assign en = EN;
        end else begin
            assign clk = 1'b0;
            assign en = 1'b0;
        end
    endgenerate

    genvar i;
    generate
        for (i = 0; i < CELLS; i = i + 1) begin : display
            (* gem_format_bits = {FORMAT, 1'b1} *)
            (* gem_args_width = ARGS_WIDTH *)
            (* gem_args_offset = i * 32 *)
            (* gem_print = _TECHMAP_CELLNAME_ *)
            (* gem_clocked = CLOCKED *)
            GEM_DISPLAY cell_ (
                .CLK(clk),
                .EN(en),
                .MSG_ID(args[i*32 +: 32])
            );
        end
    endgenerate
endmodule
