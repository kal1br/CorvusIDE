<?php

declare(strict_types=1);

require __DIR__ . '/Greeter.php';

$greeter = new Greeter();
echo $greeter->greet('world') . PHP_EOL;
