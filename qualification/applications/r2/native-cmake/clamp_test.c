#include <stdio.h>
int clamp(int v, int lo, int hi);
int main(void) {
  if (clamp(5, 0, 3) != 3 || clamp(-1, 0, 3) != 0 || clamp(2, 0, 3) != 2) { puts("FAIL"); return 1; }
  puts("ok");
  return 0;
}
