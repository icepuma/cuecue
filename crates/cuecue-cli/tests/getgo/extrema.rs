&[
    // The pair under comparison widens together. Discarded operands
    // retain the kind they had when they left the comparison.
    ("var V=min(1.0,256,int8(1))", false),
    ("var V=min(256,1.0,int8(1))", false),
    ("var V=min(256,255,1.0,int8(1))", false),
    ("var V=min(256,'z',1.0,int8(1))", false),
    ("var V=max(-256,-255,-1.0,int8(1))", false),
    ("var V=max(1.0,2,3,int8(4))", true),
    // A runtime shift keeps the operand expression and ends constant selection.
    ("var s uint;var V=min(1<<s,1e400,float32(1))", false),
    ("var s uint;var V=min(1e400,1<<s,float32(1))", false),
    ("var s uint;var V=min(1<<s,1e400,float32(1),false)", false),
    ("var s uint;var V=max(1<<s,1e400,float32(1),1<<s)", false),
    ("var s uint;var V=min(1<<s,256,1.0,int8(1))", false),
    ("var s uint;var V=min(256,1<<s,1.0,int8(1))", false),
    ("var s uint;var V=max(1<<s,1e400)", false),
    ("var s uint;var V=min(1<<s,1<<99)", false),
    ("var s uint;var V=max(1<<s,3,int8(4))", true),
]
