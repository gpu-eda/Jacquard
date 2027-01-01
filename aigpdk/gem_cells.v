// SPDX-License-Identifier: Apache-2.0
// The ports of the cells that aigpdk_nomem.lib lacks. Without them, abc_new stops, because it cannot tell which
// pins are outputs. The cells without outputs need keep, or Yosys removes them as unused.

(* keep *)
module GEM_ASSERT (input CLK, input EN, input A);
endmodule

(* keep *)
module GEM_DISPLAY (input CLK, input EN, input [31:0] MSG_ID);
endmodule

module \$__RAMGEM_SYNC_ (
    input PORT_R_CLK,
    input [12:0] PORT_R_ADDR,
    output [31:0] PORT_R_RD_DATA,
    input PORT_W_CLK,
    input [31:0] PORT_W_WR_EN,
    input [12:0] PORT_W_ADDR,
    input [31:0] PORT_W_WR_DATA
);
endmodule
