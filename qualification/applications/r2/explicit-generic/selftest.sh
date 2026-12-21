#!/bin/sh
set -e
[ "$(printf abc | wc -c | tr -d " ")" = 3 ]
echo selftest ok
