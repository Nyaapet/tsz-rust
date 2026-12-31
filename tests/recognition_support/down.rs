// Reverse the newer optional recognition schema before older schema fixtures.
concat!(
    include_str!("../../migrations/20261230220000_recognition_preview_live.down.sql"),
    "\n",
    include_str!("../../migrations/20261230210000_recognition_syntax.down.sql"),
    "\n",
    include_str!("../../migrations/20261230200000_recognition_screen.down.sql"),
    "\n",
    include_str!("../../migrations/20261230190000_recognition_relations.down.sql"),
    "\n",
    include_str!("../../migrations/20261230170000_recognition_pool.down.sql"),
    "\n",
    include_str!("../../migrations/20261230150000_recognition.down.sql"),
    "\n",
)
