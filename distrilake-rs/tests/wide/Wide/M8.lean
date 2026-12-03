import Wide.Root
def m8 : Nat := root + 8
def fib8 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib8 n + fib8 (n + 1)
theorem t8 : fib8 22 = 17711 := by native_decide
