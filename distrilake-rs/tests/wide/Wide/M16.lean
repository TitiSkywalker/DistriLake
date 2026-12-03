import Wide.Root
def m16 : Nat := root + 16
def fib16 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib16 n + fib16 (n + 1)
theorem t16 : fib16 22 = 17711 := by native_decide
