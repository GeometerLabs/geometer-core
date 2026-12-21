import pytest
from calc import div

def test_div():
    assert div(6, 3) == 2

def test_div_zero():
    with pytest.raises(ZeroDivisionError):
        div(1, 0)
