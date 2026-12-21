#!/bin/sh
[ "$(echo 2+2 | bc 2>/dev/null || expr 2 + 2)" = 4 ] && echo pass
