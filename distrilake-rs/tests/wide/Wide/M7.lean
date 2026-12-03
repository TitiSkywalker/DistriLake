import Wide.Root
def m7 : Nat := root + 7
def fib7 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib7 n + fib7 (n + 1)
theorem t7 : fib7 22 = 17711 := by native_decide
