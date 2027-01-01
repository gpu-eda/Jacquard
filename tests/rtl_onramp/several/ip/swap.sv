module swap (input logic [15:0] in, output logic [15:0] out);
    assign out = {in[7:0], in[15:8]};
endmodule
