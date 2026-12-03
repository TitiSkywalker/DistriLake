import Wide.Root
def m12 : Nat := root + 12
def fib12 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib12 n + fib12 (n + 1)
theorem t12 : fib12 22 = 17711 := by native_decide
