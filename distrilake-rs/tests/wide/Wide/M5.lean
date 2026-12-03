import Wide.Root
def m5 : Nat := root + 5
def fib5 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib5 n + fib5 (n + 1)
theorem t5 : fib5 22 = 17711 := by native_decide
