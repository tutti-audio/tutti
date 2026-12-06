//! The one arity list of the crate's tuple impls.

/// Calls `$body!` with every tuple shape from 1 to 16 parts, each as
/// `(T0 0, T1 1, ..)`: a part's type name and its field index. A tuple impl is a
/// body macro over the list.
macro_rules! for_tuples {
    ($body:ident) => {
        $body! {
            (T0 0)
            (T0 0, T1 1)
            (T0 0, T1 1, T2 2)
            (T0 0, T1 1, T2 2, T3 3)
            (T0 0, T1 1, T2 2, T3 3, T4 4)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10, T11 11)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10, T11 11, T12 12)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10, T11 11, T12 12, T13 13)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10, T11 11, T12 12, T13 13, T14 14)
            (T0 0, T1 1, T2 2, T3 3, T4 4, T5 5, T6 6, T7 7, T8 8, T9 9, T10 10, T11 11, T12 12, T13 13, T14 14, T15 15)
        }
    };
}
