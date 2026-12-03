import Wide.Root
def m3 : Nat := root + 3
def fib3 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib3 n + fib3 (n + 1)
theorem t3 : fib3 22 = 17711 := by native_decide
