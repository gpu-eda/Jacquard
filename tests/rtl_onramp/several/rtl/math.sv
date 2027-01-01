`include "width.svh"
package math;
    function automatic logic [`WIDTH-1:0] mix(logic [`WIDTH-1:0] a, logic [`WIDTH-1:0] b);
        return a ^ (b + `STEP);
    endfunction
endpackage
