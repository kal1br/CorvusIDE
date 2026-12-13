<?php
$root = 'phar://' . __DIR__ . '/phpactor.phar';
require $root . '/vendor/autoload.php';
ini_set('display_errors', 'stderr');
$app = new Phpactor\Application($root . '/vendor', __FILE__);
$app->run(null, new Symfony\Component\Console\Output\ConsoleOutput());
