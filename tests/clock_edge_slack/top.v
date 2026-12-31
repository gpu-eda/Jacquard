// Paths between the two edges of a clock, and of two clocks divided from it: `div` from its
// rising edge and `div2` from its falling one. scripts/ci/opensta_slack_check.sh compares
// their slack with OpenSTA's. Placed by hand, without wires, so there is no SDF.
module top(clk, d, o);
  input clk, d; output o;
  wire c, cn, r1, f1, r2, f2, ndiv, div, divb, divbn, dr, df, r3, ndv2, div2, d2b, e1, f3, r4;
  sky130_fd_sc_hd__clkbuf_1 cb (.A(clk), .X(c));
  sky130_fd_sc_hd__clkinv_1 ci (.A(clk), .Y(cn));
  sky130_fd_sc_hd__dfxtp_1 a_rise (.CLK(c), .D(d), .Q(r1));
  sky130_fd_sc_hd__dfxtp_1 b_fall (.CLK(cn), .D(r1), .Q(f1));
  sky130_fd_sc_hd__dfxtp_1 c_rise (.CLK(c), .D(f1), .Q(r2));
  sky130_fd_sc_hd__dfxtp_1 c2_fall (.CLK(cn), .D(f1), .Q(f2));
  sky130_fd_sc_hd__inv_1 di (.A(div), .Y(ndiv));
  sky130_fd_sc_hd__dfxtp_1 divider (.CLK(c), .D(ndiv), .Q(div));
  sky130_fd_sc_hd__clkbuf_1 db (.A(div), .X(divb));
  sky130_fd_sc_hd__clkinv_1 dbn (.A(div), .Y(divbn));
  sky130_fd_sc_hd__dfxtp_1 d_divrise (.CLK(divb), .D(r2), .Q(dr));
  sky130_fd_sc_hd__dfxtp_1 e_divfall (.CLK(divbn), .D(dr), .Q(df));
  sky130_fd_sc_hd__dfxtp_1 f_rise (.CLK(c), .D(df), .Q(r3));
  sky130_fd_sc_hd__inv_1 di2 (.A(div2), .Y(ndv2));
  sky130_fd_sc_hd__dfxtp_1 divider_n (.CLK(cn), .D(ndv2), .Q(div2));
  sky130_fd_sc_hd__clkbuf_1 db2 (.A(div2), .X(d2b));
  sky130_fd_sc_hd__dfxtp_1 g_divn (.CLK(d2b), .D(r3), .Q(e1));
  sky130_fd_sc_hd__dfxtp_1 h_fall (.CLK(cn), .D(e1), .Q(f3));
  sky130_fd_sc_hd__dfxtp_1 i_rise (.CLK(c), .D(e1), .Q(r4));
  sky130_fd_sc_hd__and3_1 oo (.A(f2), .B(f3), .C(r4), .X(o));
endmodule
