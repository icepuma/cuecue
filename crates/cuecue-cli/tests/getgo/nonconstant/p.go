package nonconstant

func value() int { return 1 }

const N = len([...]int{value()})
