// Hand-written netlist for test_cones.py. Each block names the answer it expects.
module known (clk, rst_n, en, q);
 input clk;
 input rst_n;
 input en;
 output [15:0] q;
 wire hi, lo, clk_b, clk_n, div, div_n, div_b, a, b, c, a2, a2_n;
 wire gen, gclk, pclk, r5, r5_b, r5_n, r5_p, n6, o6, r6, x7, y7, r7, r8, ram0, r9, r10, le, l11;
 wire [31:0] ram;
 wire r12;

 sky130_fd_sc_hd__conb_1 tie (.HI(hi), .LO(lo));
 // Negative: a clock tree of a buffer and an inverter.
 sky130_fd_sc_hd__clkbuf_4 cb (.A(clk), .X(clk_b));
 sky130_fd_sc_hd__clkinv_2 ci (.A(clk_b), .Y(clk_n));
 sky130_fd_sc_hd__dfrtp_1 fa (.CLK(clk_b), .D(en), .RESET_B(rst_n), .Q(a));
 sky130_fd_sc_hd__dfrtp_1 fb (.CLK(clk_n), .D(a), .RESET_B(rst_n), .Q(b));
 sky130_fd_sc_hd__dfrtp_1 fc (.CLK(clk_b), .D(b), .RESET_B(rst_n), .Q(c));
 sky130_fd_sc_hd__dfxbp_1 fd (.CLK(clk_b), .D(c), .Q(a2), .Q_N(a2_n));
 // Negative: a divided clock straight from a flop.
 sky130_fd_sc_hd__dfrtp_1 fdiv (.CLK(clk_b), .D(div_n), .RESET_B(rst_n), .Q(div));
 sky130_fd_sc_hd__inv_1 idiv (.A(div), .Y(div_n));
 sky130_fd_sc_hd__buf_2 bdiv (.A(div), .X(div_b));
 sky130_fd_sc_hd__dfxtp_1 q0 (.CLK(div_b), .D(a), .Q(q[0]));
 // Integrated clock gate: its enable is a cone, but a harmless one.
 sky130_fd_sc_hd__and2_1 g3 (.A(a), .B(b), .X(gen));
 sky130_fd_sc_hd__dlclkp_1 icg (.CLK(clk_b), .GATE(gen), .GCLK(gclk));
 sky130_fd_sc_hd__dfxtp_1 q1 (.CLK(gclk), .D(a), .Q(q[1]));
 // Positive: a plain AND gate in a clock path. The sources are clk and a flop.
 sky130_fd_sc_hd__and2_1 g4 (.A(clk_b), .B(c), .X(pclk));
 sky130_fd_sc_hd__dfxtp_1 q2 (.CLK(pclk), .D(a), .Q(q[2]));
 // Positive: one reset cone behind three pins, through a buffer and two inverters.
 sky130_fd_sc_hd__nand2_1 g5 (.A(rst_n), .B(a), .Y(r5));
 sky130_fd_sc_hd__inv_1 i5 (.A(r5), .Y(r5_n));
 sky130_fd_sc_hd__buf_1 b5 (.A(r5), .X(r5_b));
 sky130_fd_sc_hd__inv_1 i5b (.A(r5_b), .Y(r5_p));
 sky130_fd_sc_hd__dfrtp_1 q3 (.CLK(clk_b), .D(a), .RESET_B(r5_n), .Q(q[3]));
 sky130_fd_sc_hd__dfrtp_1 q4 (.CLK(clk_b), .D(a), .RESET_B(r5_p), .Q(q[4]));
 sky130_fd_sc_hd__dfstp_1 q5 (.CLK(clk_b), .D(a), .SET_B(r5), .Q(q[5]));
 // Positive, reconvergent: `a` arrives in both polarities.
 sky130_fd_sc_hd__nand2_1 g6a (.A(a), .B(b), .Y(n6));
 sky130_fd_sc_hd__or2_1 g6b (.A(a), .B(c), .X(o6));
 sky130_fd_sc_hd__and2_1 g6 (.A(n6), .B(o6), .X(r6));
 sky130_fd_sc_hd__dfrtp_1 q6 (.CLK(clk_b), .D(a), .RESET_B(r6), .Q(q[6]));
 // Positive, reconvergent, but `a` arrives in one polarity only.
 sky130_fd_sc_hd__and2_1 g7a (.A(a), .B(b), .X(x7));
 sky130_fd_sc_hd__and2_1 g7b (.A(a), .B(c), .X(y7));
 sky130_fd_sc_hd__or2_1 g7 (.A(x7), .B(y7), .X(r7));
 sky130_fd_sc_hd__dfrtp_1 q7 (.CLK(clk_b), .D(a), .RESET_B(r7), .Q(q[7]));
 // Negative: the second input is tied, so the gate is a buffer.
 sky130_fd_sc_hd__and2_1 g8 (.A(rst_n), .B(hi), .X(r8));
 sky130_fd_sc_hd__dfrtp_1 q8 (.CLK(clk_b), .D(a), .RESET_B(r8), .Q(q[8]));
 // Positive: a RAM output and an input, through an assign.
 CF_SRAM_1024x32 mem (.CLKin(clk_b), .EN(en), .R_WB(a), .DO(ram));
 assign ram0 = ram[3];
 sky130_fd_sc_hd__or2_1 g9 (.A(ram0), .B(rst_n), .X(r9));
 sky130_fd_sc_hd__dfrtp_1 q9 (.CLK(clk_b), .D(a), .RESET_B(r9), .Q(q[9]));
 // Positive: Q and Q_N of one flop are one source with two paths.
 sky130_fd_sc_hd__or2_1 g10 (.A(a2), .B(a2_n), .X(r10));
 sky130_fd_sc_hd__dfrtp_1 q10 (.CLK(clk_b), .D(a), .RESET_B(r10), .Q(q[10]));
 // Positive: a latch enable is a clock pin. The mux select is binate in one gate.
 sky130_fd_sc_hd__mux2_1 g11 (.A0(a), .A1(b), .S(c), .X(le));
 sky130_fd_sc_hd__dlxtp_1 lat (.GATE(le), .D(a), .Q(l11));
 // Negative: tied off, and tied by a controlling value.
 sky130_fd_sc_hd__dfrtp_1 q12 (.CLK(clk_b), .D(l11), .RESET_B(hi), .Q(q[12]));
 sky130_fd_sc_hd__or2_1 g13 (.A(a), .B(1'b1), .X(r12));
 sky130_fd_sc_hd__dfrtp_1 q13 (.CLK(clk_b), .D(l11), .RESET_B(r12), .Q(q[13]));
endmodule
