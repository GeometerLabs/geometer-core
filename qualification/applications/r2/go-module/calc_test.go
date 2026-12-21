package fxcalc

import "testing"

func TestMax(t *testing.T) {
	if Max(2, 3) != 3 {
		t.Fatal("max")
	}
}

func TestMaxEqual(t *testing.T) {
	if Max(4, 4) != 4 {
		t.Fatal("equal")
	}
}
